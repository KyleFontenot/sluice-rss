//! Channel recommendations: which Discover sources to suggest following.
//!
//! Two lists:
//!
//! - **Follow prompts**, shown in the edition: sources whose posts the user
//!   keeps liking ("You liked 3 posts from X: follow?"). At least
//!   [`PROMPT_MIN_LIKES`] liked posts, clearly more likes than dislikes.
//! - **Suggestions**, on the Discover page: every source scored by what
//!   the model knows (the source itself, its interests, its type) plus a
//!   bonus for sources the user's own channels link to, each with the
//!   reasons that scored.

use std::collections::HashMap;

use serde::Serialize;

use crate::features::{KIND, SOURCE, TOPIC};
use crate::model::Profile;

/// Liked posts before a source is put to the user.
pub const PROMPT_MIN_LIKES: usize = 2;

/// A source as recommendations see it.
#[derive(Debug, Clone)]
pub struct SourceInfo {
    pub key: String,
    pub title: String,
    pub kind: String,
    /// Interest ids, primary first.
    pub topics: Vec<String>,
    /// Followed, hidden or prompt dismissed: never suggested.
    pub excluded: bool,
    /// Found through the user's own channels: (where, how many links).
    pub linked_from: Option<(String, usize)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Why {
    /// Posts liked from it.
    Liked { count: usize, examples: Vec<String> },
    /// One of the user's interests.
    Interest { interest: String },
    /// A source type the user likes.
    Kind { source_kind: String },
    /// Linked from the user's own channels.
    Linked { from: String, count: usize },
}

impl Why {
    pub fn text(
        &self,
        label: &dyn Fn(&str) -> String,
        kind_label: &dyn Fn(&str) -> String,
    ) -> String {
        match self {
            Self::Liked { count: 1, .. } => "You liked one of its posts".to_owned(),
            Self::Liked { count, .. } => format!("You liked {count} of its posts"),
            Self::Interest { interest } => format!("You’re into {}", label(interest)),
            Self::Kind { source_kind } => format!("You enjoy {}", kind_label(source_kind)),
            Self::Linked { from, count: 1 } => format!("Linked from {from}"),
            Self::Linked { from, count } => format!("Linked {count} times from {from}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    pub key: String,
    pub score: f64,
    pub reasons: Vec<Why>,
}

/// Sources to prompt the user to follow, best first.
pub fn follow_prompts(profile: &Profile, sources: &[SourceInfo]) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = sources
        .iter()
        .filter(|s| !s.excluded)
        .filter_map(|s| {
            let st = profile.source(&s.key)?;
            if st.liked < PROMPT_MIN_LIKES || st.liked < 2 * st.disliked + 1 {
                return None;
            }
            let pref = profile.pref(&format!("{SOURCE}{}", s.key));
            if pref <= 0.2 {
                return None;
            }
            #[allow(clippy::cast_precision_loss)]
            let score = pref + 0.1 * st.liked as f64;
            Some(Suggestion {
                key: s.key.clone(),
                score,
                reasons: vec![Why::Liked {
                    count: st.liked,
                    examples: st.titles.clone(),
                }],
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
    out
}

/// Every source worth suggesting, scored, best first (at most `limit`).
pub fn suggestions(profile: &Profile, sources: &[SourceInfo], limit: usize) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = sources
        .iter()
        .filter(|s| !s.excluded)
        .filter_map(|s| {
            let mut reasons = Vec::new();
            let mut score = 0.0;
            if let Some(st) = profile.source(&s.key)
                && st.liked > 0
            {
                reasons.push(Why::Liked {
                    count: st.liked,
                    examples: st.titles.clone(),
                });
            }
            score += 0.5 * profile.pref(&format!("{SOURCE}{}", s.key));
            let mut topic_score = 0.0;
            let mut weight = 0.0;
            for (i, t) in s.topics.iter().enumerate() {
                let w = if i == 0 { 2.0 } else { 1.0 };
                let p = profile.pref(&format!("{TOPIC}{t}"));
                topic_score += w * p;
                weight += w;
                if p > 0.25 {
                    reasons.push(Why::Interest {
                        interest: t.clone(),
                    });
                }
            }
            if weight > 0.0 {
                score += 0.35 * topic_score / weight;
            }
            let kp = profile.pref(&format!("{KIND}{}", s.kind));
            score += 0.1 * kp;
            if kp > 0.4 && !reasons.is_empty() {
                reasons.push(Why::Kind {
                    source_kind: s.kind.clone(),
                });
            }
            if let Some((from, count)) = &s.linked_from {
                #[allow(clippy::cast_precision_loss)]
                let bonus = 0.15 * ((*count).min(4) as f64) / 4.0;
                score += bonus;
                reasons.push(Why::Linked {
                    from: from.clone(),
                    count: *count,
                });
            }
            (score > 0.05 && !reasons.is_empty()).then(|| Suggestion {
                key: s.key.clone(),
                score,
                reasons,
            })
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
    out.truncate(limit);
    out
}

/// Interest ids by how many sources carry them, for labels and coverage.
pub fn topic_counts(sources: &[SourceInfo]) -> HashMap<&str, usize> {
    let mut m = HashMap::new();
    for s in sources {
        for t in &s.topics {
            *m.entry(t.as_str()).or_default() += 1;
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Signal, SignalKind, signal_value};

    fn source(key: &str, topic: &str, kind: &str) -> SourceInfo {
        SourceInfo {
            key: key.into(),
            title: key.to_uppercase(),
            kind: kind.into(),
            topics: vec![topic.into()],
            excluded: false,
            linked_from: None,
        }
    }

    fn signal(key: &str, topic: &str, kind: SignalKind, title: &str) -> Signal {
        Signal {
            kind,
            value: signal_value(kind, 0.0, 0),
            at: 0,
            features: vec![
                (format!("t:{topic}"), 1.0),
                (format!("s:{key}"), 1.0),
                ("y:youtube".into(), 1.0),
            ],
            title: title.into(),
            source: Some(key.into()),
        }
    }

    #[test]
    fn prompts_need_repeated_likes() {
        let sources = vec![
            source("a", "space", "rss"),
            source("b", "space", "rss"),
            source("c", "golf", "rss"),
        ];
        let signals = vec![
            signal("a", "space", SignalKind::More, "A1"),
            signal("a", "space", SignalKind::More, "A2"),
            signal("a", "space", SignalKind::Dwell, "A3"),
            signal("b", "space", SignalKind::More, "B1"),
            signal("c", "golf", SignalKind::More, "C1"),
            signal("c", "golf", SignalKind::More, "C2"),
            signal("c", "golf", SignalKind::Less, "C3"),
        ];
        let mut signals = signals;
        // Dwell counts as liked only when read properly.
        signals[2].value = signal_value(SignalKind::Dwell, 400.0, 500);
        let p = Profile::build(&signals, &[], 0);
        let prompts = follow_prompts(&p, &sources);
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert_eq!(prompts[0].key, "a");
        assert_eq!(
            prompts[0].reasons,
            [Why::Liked {
                count: 3,
                examples: vec!["A1".into(), "A2".into(), "A3".into()]
            }]
        );
        let mut excluded = sources.clone();
        excluded[0].excluded = true;
        assert!(follow_prompts(&p, &excluded).is_empty());
    }

    #[test]
    fn suggestions_rank_by_interest_and_links() {
        let mut sources = vec![
            source("liked", "space", "youtube"),
            source("same-topic", "space", "rss"),
            source("linked", "cooking", "rss"),
            source("unknown", "golf", "rss"),
        ];
        sources[2].linked_from = Some(("Kottke".into(), 3));
        let signals = vec![
            signal("liked", "space", SignalKind::More, "L1"),
            signal("liked", "space", SignalKind::More, "L2"),
        ];
        let p = Profile::build(&signals, &[], 0);
        let s = suggestions(&p, &sources, 10);
        let keys: Vec<&str> = s.iter().map(|x| x.key.as_str()).collect();
        assert_eq!(keys, ["liked", "same-topic", "linked"]);
        assert!(s[1].reasons.contains(&Why::Interest {
            interest: "space".into()
        }));
        let label = |t: &str| t.to_owned();
        let kinds = |k: &str| format!("{k}s");
        assert_eq!(
            s[2].reasons[0].text(&label, &kinds),
            "Linked 3 times from Kottke"
        );
        assert_eq!(topic_counts(&sources)["space"], 2);
    }
}
