//! Deterministic rules: match new entries on their text and act on them.

use regex::{Regex, RegexBuilder};
use sluice_store::{EntryStatus, Ingest, Rule};

pub const FIELDS: &[&str] = &["title", "author", "url", "content", "any"];
pub const MATCH_TYPES: &[&str] = &["contains", "words", "regex"];
pub const ACTIONS: &[&str] = &[
    "mute",
    "mark_read",
    "star",
    "boost",
    "demote",
    "full_text",
    "skip_ai",
];
/// How much one boost or demote moves an entry's score.
pub const SCORE_STEP: i64 = 10;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RuleError {
    #[error("unknown field {0:?}; use one of: title, author, url, content, any")]
    Field(String),
    #[error("unknown match type {0:?}; use contains or regex")]
    MatchType(String),
    #[error(
        "unknown action {0:?}; use one of: mute, mark_read, star, boost, demote, full_text, skip_ai"
    )]
    Action(String),
    #[error("the pattern is empty")]
    EmptyPattern,
    #[error("invalid regular expression: {0}")]
    Regex(String),
}

enum Matcher {
    Contains(String),
    Regex(Regex),
}

fn matcher(match_type: &str, pattern: &str) -> Result<Matcher, RuleError> {
    if pattern.trim().is_empty() {
        return Err(RuleError::EmptyPattern);
    }
    match match_type {
        "contains" => Ok(Matcher::Contains(pattern.to_lowercase())),
        // Whole words or a phrase: the pattern may not continue a word on
        // either side, except that its last word may be plural ("deal"
        // matches "Deals" but not "ideal" or "dealer"). Spaces in it match
        // any run of whitespace.
        "words" => {
            let words: Vec<String> = pattern.split_whitespace().map(regex::escape).collect();
            RegexBuilder::new(&format!(
                r"(?:^|[^\w])(?:{})(?:s|es|'s)?(?:$|[^\w])",
                words.join(r"\s+")
            ))
            .case_insensitive(true)
            .build()
            .map(Matcher::Regex)
            .map_err(|e| RuleError::Regex(e.to_string()))
        }
        "regex" => RegexBuilder::new(pattern)
            .case_insensitive(true)
            .size_limit(1 << 20)
            .dfa_size_limit(1 << 20)
            .build()
            .map(Matcher::Regex)
            .map_err(|e| RuleError::Regex(e.to_string())),
        other => Err(RuleError::MatchType(other.to_owned())),
    }
}

/// Checks a rule's field, match type, pattern and action.
pub fn validate(
    field: &str,
    match_type: &str,
    pattern: &str,
    action: &str,
) -> Result<(), RuleError> {
    if !FIELDS.contains(&field) {
        return Err(RuleError::Field(field.to_owned()));
    }
    if !ACTIONS.contains(&action) {
        return Err(RuleError::Action(action.to_owned()));
    }
    matcher(match_type, pattern).map(|_| ())
}

/// The text of an entry that rules look at.
pub struct Subject<'a> {
    pub channel_id: i64,
    /// The Feeds the entry's channel is in.
    pub feed_ids: &'a [i64],
    pub title: &'a str,
    pub author: &'a str,
    pub url: &'a str,
    /// HTML; converted to text only if a rule needs it.
    pub content: &'a str,
}

pub struct CompiledRule {
    pub rule: Rule,
    matcher: Matcher,
}

impl CompiledRule {
    fn applies_to(&self, s: &Subject<'_>) -> bool {
        self.rule.channel_id.is_none_or(|id| id == s.channel_id)
            && self.rule.feed_id.is_none_or(|id| s.feed_ids.contains(&id))
    }

    fn hit(&self, text: &str) -> bool {
        match &self.matcher {
            Matcher::Contains(needle) => text.to_lowercase().contains(needle),
            Matcher::Regex(re) => re.is_match(text),
        }
    }
}

/// Compiles enabled rules, skipping (and logging) any that no longer compile.
pub fn compile(rules: Vec<Rule>) -> Vec<CompiledRule> {
    rules
        .into_iter()
        .filter(|r| r.enabled)
        .filter_map(|rule| match matcher(&rule.match_type, &rule.pattern) {
            Ok(matcher) => Some(CompiledRule { rule, matcher }),
            Err(e) => {
                tracing::warn!(rule_id = rule.id, error = %e, "skipping invalid rule");
                None
            }
        })
        .collect()
}

/// Effects beyond what `Ingest` stores.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Effects {
    pub full_text: bool,
    pub matched: usize,
}

/// Runs `rules` over one entry, recording their actions in `ingest`.
pub fn apply(rules: &[CompiledRule], s: &Subject<'_>, ingest: &mut Ingest) -> Effects {
    let mut effects = Effects::default();
    let mut content_text: Option<String> = None;
    for r in rules.iter().filter(|r| r.applies_to(s)) {
        let hit = match r.rule.field.as_str() {
            "title" => r.hit(s.title),
            "author" => r.hit(s.author),
            "url" => r.hit(s.url),
            field => {
                let text = content_text.get_or_insert_with(|| crate::parse::plain_text(s.content));
                (field == "content" && r.hit(text))
                    || (field == "any"
                        && (r.hit(s.title) || r.hit(s.author) || r.hit(s.url) || r.hit(text)))
            }
        };
        if !hit {
            continue;
        }
        effects.matched += 1;
        match r.rule.action.as_str() {
            "mute" => {
                ingest.status = Some(EntryStatus::Removed);
                ingest
                    .filtered_reason
                    .get_or_insert_with(|| format!("Rule: {}", r.rule.name));
            }
            "mark_read" => {
                if ingest.status != Some(EntryStatus::Removed) {
                    ingest.status = Some(EntryStatus::Read);
                }
            }
            "star" => ingest.starred = true,
            "boost" => ingest.score += SCORE_STEP,
            "demote" => ingest.score -= SCORE_STEP,
            "full_text" => effects.full_text = true,
            "skip_ai" => ingest.skip_ai = true,
            _ => {}
        }
    }
    effects
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: i64, field: &str, match_type: &str, pattern: &str, action: &str) -> Rule {
        Rule {
            id,
            name: format!("r{id}"),
            enabled: true,
            channel_id: None,
            feed_id: None,
            field: field.into(),
            match_type: match_type.into(),
            pattern: pattern.into(),
            action: action.into(),
            position: 0,
            created_at: String::new(),
        }
    }

    fn subject<'a>(title: &'a str, content: &'a str) -> Subject<'a> {
        Subject {
            channel_id: 1,
            feed_ids: &[2, 3],
            title,
            author: "",
            url: "https://example.com/a",
            content,
        }
    }

    #[test]
    fn mute_and_boost() {
        let rules = compile(vec![
            rule(1, "title", "contains", "SPONSORED", "mute"),
            rule(2, "content", "regex", r"\bsvelte\s*5\b", "boost"),
            rule(3, "any", "contains", "nothing-matches", "star"),
        ]);
        let mut ingest = Ingest::default();
        let fx = apply(
            &rules,
            &subject("Sponsored: buy now", "<p>All about <b>Svelte 5</b></p>"),
            &mut ingest,
        );
        assert_eq!(fx.matched, 2);
        assert_eq!(ingest.status, Some(EntryStatus::Removed));
        assert_eq!(ingest.filtered_reason.as_deref(), Some("Rule: r1"));
        assert_eq!(ingest.score, SCORE_STEP);
        assert!(!ingest.starred);
    }

    #[test]
    fn scope_and_disabled() {
        let mut other_channel = rule(1, "title", "contains", "x", "star");
        other_channel.channel_id = Some(99);
        let mut disabled = rule(2, "title", "contains", "x", "star");
        disabled.enabled = false;
        let mut other_feed = rule(4, "title", "contains", "x", "star");
        other_feed.feed_id = Some(4);
        // The channel is in Feeds 2 and 3: a rule for either applies.
        let mut one_of_its_feeds = rule(3, "title", "contains", "x", "mark_read");
        one_of_its_feeds.feed_id = Some(3);
        let rules = compile(vec![other_channel, disabled, other_feed, one_of_its_feeds]);
        let mut ingest = Ingest::default();
        apply(&rules, &subject("x", ""), &mut ingest);
        assert!(!ingest.starred);
        assert_eq!(ingest.status, Some(EntryStatus::Read));
    }

    #[test]
    fn validation() {
        assert!(validate("title", "regex", "(unclosed", "mute").is_err());
        assert!(validate("title", "words", "deal", "mute").is_ok());
        assert!(validate("body", "contains", "x", "mute").is_err());
        assert!(validate("title", "contains", "  ", "mute").is_err());
        assert!(validate("title", "contains", "x", "delete").is_err());
        assert!(validate("any", "regex", "^ad:", "mute").is_ok());
    }

    #[test]
    fn words_match_whole_words_only() {
        let m = matcher("words", "deal").unwrap();
        let hit = |s: &str| match &m {
            Matcher::Regex(re) => re.is_match(s),
            Matcher::Contains(_) => unreachable!(),
        };
        assert!(hit("Deals? No: Deal of the day"));
        assert!(hit("deal"));
        assert!(hit("Deals: Apple Watch $90 off"));
        assert!(hit("A (deal)."));
        assert!(!hit("Towards the ideal web app"));
        assert!(!hit("dealer"));
        let phrase = matcher("words", "  black   friday ").unwrap();
        match phrase {
            Matcher::Regex(re) => {
                assert!(re.is_match("Best Black\nFriday deals"));
                assert!(!re.is_match("blackfriday"));
            }
            Matcher::Contains(_) => unreachable!(),
        }
        let money = matcher("words", "$5").unwrap();
        match money {
            Matcher::Regex(re) => assert!(re.is_match("only $5 today")),
            Matcher::Contains(_) => unreachable!(),
        }
    }
}
