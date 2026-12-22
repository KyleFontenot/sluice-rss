//! Classifying new entries as keep, ad or low value.

use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sluice_sources::parse::plain_text;
use sluice_store::Feedback;

use crate::json;

/// A classification of one entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// keep, ad or low_value.
    pub verdict: String,
    pub confidence: f64,
    pub reason: String,
}

/// What the model is shown about one entry.
#[derive(Debug, Clone)]
pub struct Item {
    pub feed: String,
    pub title: String,
    pub url: String,
    pub content: String,
}

pub const SYSTEM: &str = "You sort entries from one person's RSS feeds so they only see what is worth reading. For each entry choose a verdict:
- keep: real content: news, reporting, analysis, tutorials, reviews, announcements, opinion, stories, podcast and video episodes.
- ad: the post itself exists to sell: sponsored posts written for an advertiser, paid promotions, deal and coupon roundups, shopping lists built for affiliate links, product press releases.
- low_value: no substance: clickbait with no content, spam, empty link posts, quizzes, filler such as open threads or SEO pages.
A sponsor message, \"brought to you by\" line or affiliate disclosure inside otherwise real content is still keep. When unsure, choose keep. confidence is from 0 to 1. reason is at most 12 words.
Reply with only a JSON array with one object per entry, in the same order:
[{\"n\": 1, \"verdict\": \"keep\", \"confidence\": 0.9, \"reason\": \"...\"}]";

/// Characters of each entry's text shown to the model.
const EXCERPT_CHARS: usize = 700;

/// Hash of what the model sees, so identical text isn't classified twice.
pub fn content_hash(title: &str, content: &str) -> String {
    let text = plain_text(content);
    let excerpt: String = text.chars().take(4000).collect();
    let mut hasher = Sha256::new();
    hasher.update(title.trim().as_bytes());
    hasher.update(b"\n");
    hasher.update(excerpt.as_bytes());
    hex::encode(&hasher.finalize()[..16])
}

/// Obvious cases that need no model: explicit sponsorship labels.
pub fn heuristic(title: &str, content: &str) -> Option<Verdict> {
    let t = title.trim().to_lowercase();
    let title_markers = [
        "sponsored:",
        "[sponsored]",
        "(sponsored)",
        "sponsored post:",
        "advertisement:",
        "[ad]",
        "promoted:",
        "paid post:",
        "partner content:",
    ];
    let labelled = title_markers
        .iter()
        .any(|m| t.starts_with(m) || (m.starts_with(['[', '(']) && t.ends_with(m)));
    if labelled {
        return Some(Verdict {
            verdict: "ad".into(),
            confidence: 0.97,
            reason: "Labelled as sponsored".into(),
        });
    }
    let text = plain_text(content).to_lowercase();
    let head: String = text.chars().take(400).collect();
    let body_markers = [
        "this post is sponsored by",
        "this is a sponsored post",
        "this article is sponsored by",
        "sponsored content from",
        "this content is paid for by",
    ];
    if body_markers.iter().any(|m| head.contains(m)) {
        return Some(Verdict {
            verdict: "ad".into(),
            confidence: 0.95,
            reason: "Says it is sponsored".into(),
        });
    }
    None
}

/// The user message for a batch.
pub fn prompt(items: &[Item], examples: &[(String, Feedback)]) -> String {
    let mut out = String::new();
    if !examples.is_empty() {
        out.push_str("The reader corrected earlier verdicts like this:\n");
        for (feed, f) in examples {
            out.push_str(&format!("- \"{}\" ({}): {}\n", f.title, feed, f.verdict));
        }
        out.push('\n');
    }
    out.push_str("Entries:\n");
    for (i, item) in items.iter().enumerate() {
        let text = plain_text(&item.content);
        let mut excerpt: String = text.chars().take(EXCERPT_CHARS).collect();
        if text.chars().count() > EXCERPT_CHARS {
            excerpt.push('…');
        }
        out.push_str(&format!(
            "\n{}. Feed: {}\nTitle: {}\nLink: {}\nText: {}\n",
            i + 1,
            item.feed,
            item.title.trim(),
            item.url,
            if excerpt.trim().is_empty() {
                "(none)"
            } else {
                excerpt.trim()
            }
        ));
    }
    out
}

/// Maps the many ways a model may name a verdict onto the three.
fn normalise_verdict(raw: &str) -> Option<&'static str> {
    let v = raw.trim().to_lowercase().replace(['-', ' '], "_");
    match v.as_str() {
        "keep" | "ok" | "good" | "worth_reading" | "show" => Some("keep"),
        "ad" | "ads" | "advert" | "advertisement" | "sponsored" | "promotion" | "promo"
        | "affiliate" => Some("ad"),
        "low_value" | "lowvalue" | "low" | "spam" | "clickbait" | "filler" | "junk" => {
            Some("low_value")
        }
        _ => None,
    }
}

fn verdict_from(v: &Value) -> Option<Verdict> {
    let verdict = normalise_verdict(&json::str_field(v, "verdict")?)?;
    let mut confidence = json::num_field(v, "confidence").unwrap_or(0.5);
    if confidence > 1.0 && confidence <= 100.0 {
        confidence /= 100.0;
    }
    let reason = json::str_field(v, "reason").unwrap_or_default();
    Some(Verdict {
        verdict: verdict.to_owned(),
        confidence: confidence.clamp(0.0, 1.0),
        reason: reason.chars().take(160).collect(),
    })
}

/// Reads the model's reply for a batch of `count` entries. Entries the
/// reply doesn't cover come back as `None`.
pub fn parse(reply: &str, count: usize) -> Vec<Option<Verdict>> {
    let mut out = vec![None; count];
    let Some(value) = json::extract(reply) else {
        return out;
    };
    let list: Vec<Value> = match value {
        Value::Array(list) => list,
        Value::Object(ref map) => {
            // {"results": [...]} or a bare object for a single entry.
            match map.values().find_map(|v| v.as_array().cloned()) {
                Some(list) => list,
                None => vec![value],
            }
        }
        _ => return out,
    };
    for (position, v) in list.iter().enumerate() {
        let index = json::num_field(v, "n")
            .or_else(|| json::num_field(v, "id"))
            .and_then(|n| {
                let n = n as i64;
                usize::try_from(n - 1).ok()
            })
            .filter(|i| *i < count)
            .unwrap_or(position);
        if index < count && out[index].is_none() {
            out[index] = verdict_from(v);
        }
    }
    out
}

/// The Filtered-bin reason shown for a hidden entry.
pub fn filtered_reason(v: &Verdict) -> String {
    let label = match v.verdict.as_str() {
        "ad" => "Ad",
        _ => "Low value",
    };
    if v.reason.is_empty() {
        format!("AI: {label}")
    } else {
        format!("AI: {label} ({})", v.reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batches_leniently() {
        let reply = r#"Here you go:
```json
[{"n": 2, "verdict": "Sponsored", "confidence": "90%", "reason": "deal roundup"},
 {"n": 1, "verdict": "keep", "confidence": 0.8, "reason": "news"},]
```"#;
        let got = parse(reply, 3);
        assert_eq!(got[0].as_ref().unwrap().verdict, "keep");
        let second = got[1].as_ref().unwrap();
        assert_eq!((second.verdict.as_str(), second.confidence), ("ad", 0.9));
        assert!(got[2].is_none());

        let single = parse(
            r#"{"verdict": "low value", "confidence": 70, "reason": "quiz"}"#,
            1,
        );
        assert_eq!(single[0].as_ref().unwrap().verdict, "low_value");
        assert!((single[0].as_ref().unwrap().confidence - 0.7).abs() < 1e-9);

        let wrapped = parse(r#"{"results": [{"verdict": "keep", "confidence": 1}]}"#, 1);
        assert_eq!(wrapped[0].as_ref().unwrap().verdict, "keep");
        assert!(parse("I think it is fine", 1)[0].is_none());
        assert!(parse(r#"[{"verdict": "maybe"}]"#, 1)[0].is_none());
    }

    #[test]
    fn heuristics_catch_labels_only() {
        assert_eq!(
            heuristic("Sponsored: Try our VPN", "").unwrap().verdict,
            "ad"
        );
        assert!(heuristic("Why sponsored content is everywhere", "").is_none());
        assert!(
            heuristic(
                "A new keyboard",
                "<p>This post is sponsored by Keychron.</p>"
            )
            .is_some()
        );
    }

    #[test]
    fn prompt_numbers_entries_and_shows_feedback() {
        let items = vec![Item {
            feed: "The Verge".into(),
            title: "Deals".into(),
            url: "https://v.example/1".into(),
            content: "<p>Save 30%</p>".into(),
        }];
        let fb = vec![(
            "The Verge".to_owned(),
            Feedback {
                title: "Best TV deals".into(),
                verdict: "ad".into(),
            },
        )];
        let p = prompt(&items, &fb);
        assert!(p.contains("1. Feed: The Verge"));
        assert!(p.contains("\"Best TV deals\" (The Verge): ad"));
        assert!(p.contains("Text: Save 30%"));
        assert_eq!(content_hash("Deals", "<p>Save 30%</p>").len(), 32);
    }
}
