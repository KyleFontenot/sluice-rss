//! The interest model: what a user's reactions say they like.
//!
//! Every reaction is a [`Signal`]: a kind, a signed value and the features
//! of the post it was about. The [`Profile`] is rebuilt from the signals
//! (it is cheap: a few thousand rows): for each feature it sums the
//! positive and the negative evidence, each signal's share decaying with
//! a half-life ([`HALF_LIFE_DAYS`], shorter for implicit signals), and
//! weighted by the feature's weight in the post. A feature's preference is
//!
//! ```text
//! pref = (pos - neg) / (pos + neg + PRIOR)        in (-1, 1)
//! ```
//!
//! so one like is a hint and ten are a conviction, and a feature never seen
//! is 0. The user's own edits override it: a muted interest is -1, a
//! boosted one at least +0.5. Everything is explainable: each feature keeps
//! the titles of the posts that taught it.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::features::{self, Features, KEYWORD, KIND, SOURCE, TOPIC};

/// Half-life of explicit signals (thumbs, follow, hide, save).
pub const HALF_LIFE_DAYS: f64 = 45.0;
/// Half-life of implicit signals (opening, reading time, skipping).
pub const IMPLICIT_HALF_LIFE_DAYS: f64 = 21.0;
/// Pseudo-count: how much evidence it takes to be sure.
pub const PRIOR: f64 = 2.0;
/// Signals from the user's own Feeds count this much (they are about
/// channels already followed; they still say what topics appeal).
pub const OWN_FEEDS_WEIGHT: f64 = 0.5;
/// Signals older than this are ignored (and may be pruned).
pub const MAX_AGE_DAYS: f64 = 240.0;
/// A post the user liked this much counts as liked for follow prompts.
pub const LIKED: f64 = 1.0;

/// How much each family of features counts in a prediction.
const FAMILY_WEIGHTS: [(&str, f64); 4] =
    [(TOPIC, 0.35), (KEYWORD, 0.3), (SOURCE, 0.25), (KIND, 0.1)];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    /// "More like this" (thumbs up).
    More,
    /// "Not for me" (thumbs down).
    Less,
    /// Opened the post.
    Open,
    /// Read it for a while (seconds, against its length).
    Dwell,
    /// Scrolled past it quickly.
    Skip,
    /// Saved it for later.
    Save,
    /// Followed its source.
    Follow,
    /// Hid its source.
    Hide,
    /// Starred (a post in the user's own Feeds).
    Star,
}

impl SignalKind {
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(s.to_owned())).ok()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::More => "more",
            Self::Less => "less",
            Self::Open => "open",
            Self::Dwell => "dwell",
            Self::Skip => "skip",
            Self::Save => "save",
            Self::Follow => "follow",
            Self::Hide => "hide",
            Self::Star => "star",
        }
    }

    pub fn explicit(self) -> bool {
        matches!(
            self,
            Self::More | Self::Less | Self::Save | Self::Follow | Self::Hide | Self::Star
        )
    }
}

/// Seconds a reader takes for `words` words (about 240 a minute), within
/// sensible bounds: a short post still takes a moment, a long read isn't
/// expected to be finished.
pub fn expected_seconds(words: usize) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let w = words as f64;
    (w / 4.0).clamp(20.0, 300.0)
}

/// The value of a signal. `seconds` and `words` matter for dwell only.
pub fn signal_value(kind: SignalKind, seconds: f64, words: usize) -> f64 {
    match kind {
        SignalKind::More => 3.0,
        SignalKind::Less => -3.0,
        SignalKind::Open => 0.5,
        SignalKind::Skip => -0.25,
        SignalKind::Save => 2.0,
        SignalKind::Star => 2.0,
        SignalKind::Follow => 4.0,
        SignalKind::Hide => -4.0,
        SignalKind::Dwell => {
            if seconds < 5.0 {
                // Opened and straight back: not what they hoped.
                -0.4
            } else {
                let ratio = (seconds / expected_seconds(words)).min(1.0);
                0.3 + 1.7 * ratio
            }
        }
    }
}

/// One reaction, with the features of the post it was about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub kind: SignalKind,
    pub value: f64,
    /// Unix seconds.
    pub at: i64,
    pub features: Features,
    /// The post's title, to explain what was learned.
    pub title: String,
    /// The Discover source's key; `None` for the user's own Feeds.
    pub source: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditAction {
    /// "Not interested": never predicted, never explored.
    Mute,
    /// "More of this".
    Boost,
}

/// Evidence about one feature.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stat {
    pub pos: f64,
    pub neg: f64,
    /// Titles of the posts liked for it, most recent first (at most 3).
    pub liked: Vec<String>,
}

/// What signals say about one source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceStat {
    /// Posts liked (thumbs up, saved, or read properly).
    pub liked: usize,
    /// Posts disliked.
    pub disliked: usize,
    /// Posts opened.
    pub opened: usize,
    /// Titles liked, most recent first (at most 3).
    pub titles: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Profile {
    stats: HashMap<String, Stat>,
    edits: HashMap<String, EditAction>,
    sources: HashMap<String, SourceStat>,
    /// Signals counted (not too old).
    pub signals: usize,
    /// Of which explicit.
    pub explicit: usize,
}

/// What the model predicts for a post, and the feature that counted most.
#[derive(Debug, Clone, PartialEq)]
pub struct Prediction {
    /// In about (-1, 1); 0 when nothing is known.
    pub score: f64,
    /// The feature with the largest positive contribution, if any.
    pub because: Option<String>,
}

fn decay(age_days: f64, half_life: f64) -> f64 {
    0.5f64.powf(age_days.max(0.0) / half_life)
}

impl Profile {
    /// Builds the profile from signals (any order) at time `now` (unix s).
    pub fn build(signals: &[Signal], edits: &[(String, EditAction)], now: i64) -> Self {
        let mut p = Self {
            edits: edits.iter().cloned().collect(),
            ..Self::default()
        };
        // Several signals about one post (opened, read, 👍) count it once
        // per source; posts are told apart by title.
        let mut counted: std::collections::HashSet<(&str, &str, u8)> =
            std::collections::HashSet::new();
        let mut ordered: Vec<&Signal> = signals.iter().collect();
        // Newest first, so the titles kept are the most recent.
        ordered.sort_by_key(|s| std::cmp::Reverse(s.at));
        for s in ordered {
            #[allow(clippy::cast_precision_loss)]
            let age = (now - s.at) as f64 / 86_400.0;
            if age > MAX_AGE_DAYS {
                continue;
            }
            p.signals += 1;
            if s.kind.explicit() {
                p.explicit += 1;
            }
            let half_life = if s.kind.explicit() {
                HALF_LIFE_DAYS
            } else {
                IMPLICIT_HALF_LIFE_DAYS
            };
            let own = if s.source.is_none() {
                OWN_FEEDS_WEIGHT
            } else {
                1.0
            };
            let v = s.value * decay(age, half_life) * own;
            for (f, w) in &s.features {
                let stat = p.stats.entry(f.clone()).or_default();
                if v > 0.0 {
                    stat.pos += v * w;
                    if s.value >= LIKED && stat.liked.len() < 3 && !stat.liked.contains(&s.title) {
                        stat.liked.push(s.title.clone());
                    }
                } else {
                    stat.neg += -v * w;
                }
            }
            if let Some(src) = &s.source {
                let st = p.sources.entry(src.clone()).or_default();
                let mut first = |what: u8| counted.insert((src.as_str(), s.title.as_str(), what));
                match s.kind {
                    SignalKind::Open if first(0) => st.opened += 1,
                    SignalKind::Open | SignalKind::Follow | SignalKind::Hide => {}
                    _ if s.value >= LIKED => {
                        if first(1) {
                            st.liked += 1;
                        }
                        if st.titles.len() < 3 && !st.titles.contains(&s.title) {
                            st.titles.push(s.title.clone());
                        }
                    }
                    _ if s.value <= -LIKED && first(2) => st.disliked += 1,
                    _ => {}
                }
            }
        }
        p
    }

    pub fn stat(&self, feature: &str) -> Option<&Stat> {
        self.stats.get(feature)
    }

    pub fn edit(&self, feature: &str) -> Option<EditAction> {
        self.edits.get(feature).copied()
    }

    pub fn source(&self, key: &str) -> Option<&SourceStat> {
        self.sources.get(key)
    }

    /// How much evidence there is about a feature.
    pub fn confidence(&self, feature: &str) -> f64 {
        self.stats.get(feature).map_or(0.0, |s| s.pos + s.neg)
    }

    /// The learned preference for a feature, in (-1, 1), with edits applied.
    pub fn pref(&self, feature: &str) -> f64 {
        let learned = self
            .stats
            .get(feature)
            .map_or(0.0, |s| (s.pos - s.neg) / (s.pos + s.neg + PRIOR));
        match self.edits.get(feature) {
            Some(EditAction::Mute) => -1.0,
            Some(EditAction::Boost) => learned.max(0.0) * 0.5 + 0.5,
            None => learned,
        }
    }

    /// Whether any of a post's features is muted.
    pub fn muted(&self, features: &Features) -> bool {
        features
            .iter()
            .any(|(f, _)| self.edits.get(f) == Some(&EditAction::Mute))
    }

    /// Predicts how much the user will like a post with these features.
    pub fn predict(&self, features: &Features) -> Prediction {
        let mut score = 0.0;
        let mut best: Option<(String, f64)> = None;
        for (family, fw) in FAMILY_WEIGHTS {
            for (f, w) in features.iter().filter(|(f, _)| f.starts_with(family)) {
                let c = fw * w * self.pref(f);
                score += c;
                if c > 0.0 && best.as_ref().is_none_or(|(_, b)| c > *b) {
                    best = Some((f.clone(), c));
                }
            }
        }
        Prediction {
            score,
            because: best.map(|(f, _)| f),
        }
    }

    /// Beta parameters of an interest (`t:` feature) for Thompson sampling:
    /// one plus the evidence for and against.
    pub fn arm(&self, feature: &str) -> (f64, f64) {
        let s = self.stats.get(feature).cloned().unwrap_or_default();
        let (mut a, b) = (1.0 + s.pos, 1.0 + s.neg);
        if self.edits.get(feature) == Some(&EditAction::Boost) {
            a += 3.0;
        }
        (a, b)
    }

    /// Features learned about, strongest first: (feature, affinity,
    /// confidence), where affinity is the preference scaled by how sure
    /// the model is. Only `t:`, `k:` and `y:` features (sources are shown
    /// as suggestions instead).
    pub fn interests(&self, min_confidence: f64) -> Vec<(String, f64, f64)> {
        let mut list: Vec<(String, f64, f64)> = self
            .stats
            .iter()
            .filter(|(f, _)| {
                let fam = features::family(f);
                fam == TOPIC || fam == KEYWORD || fam == KIND
            })
            .map(|(f, s)| {
                let conf = s.pos + s.neg;
                let affinity = self.pref(f) * (1.0 - (-conf / 2.0).exp());
                (f.clone(), affinity, conf)
            })
            .filter(|(f, _, c)| *c >= min_confidence || self.edits.contains_key(f))
            .collect();
        for f in self.edits.keys() {
            if !self.stats.contains_key(f) {
                list.push((f.clone(), self.pref(f), 0.0));
            }
        }
        list.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list
    }

    /// Sources' stats, for follow prompts.
    pub fn sources(&self) -> impl Iterator<Item = (&String, &SourceStat)> {
        self.sources.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    fn feats(topic: &str, kw: &[&str], src: &str) -> Features {
        let mut f: Features = vec![(format!("t:{topic}"), 1.0)];
        for k in kw {
            #[allow(clippy::cast_precision_loss)]
            f.push((format!("k:{k}"), 1.0 / kw.len() as f64));
        }
        f.push((format!("s:{src}"), 1.0));
        f.push(("y:rss".into(), 1.0));
        f
    }

    fn sig(kind: SignalKind, at: i64, f: Features, title: &str) -> Signal {
        Signal {
            kind,
            value: signal_value(kind, 0.0, 0),
            at,
            features: f,
            title: title.into(),
            source: f_source(title),
        }
    }

    fn f_source(_: &str) -> Option<String> {
        Some("src".into())
    }

    #[test]
    fn likes_and_dislikes_move_preferences() {
        let now = 100 * DAY;
        let wood = feats("woodworking", &["dovetail", "chisel"], "a");
        let golf = feats("golf", &["swing"], "b");
        let signals = vec![
            sig(SignalKind::More, now - DAY, wood.clone(), "Dovetails"),
            sig(SignalKind::More, now - 2 * DAY, wood.clone(), "Chisels"),
            sig(SignalKind::Less, now - DAY, golf.clone(), "Golf swing"),
        ];
        let p = Profile::build(&signals, &[], now);
        assert!(p.pref("t:woodworking") > 0.5);
        assert!(p.pref("t:golf") < -0.4);
        assert_eq!(p.pref("t:space"), 0.0);
        assert!(p.predict(&wood).score > 0.3);
        assert!(p.predict(&golf).score < -0.2);
        assert_eq!(p.predict(&wood).because.as_deref(), Some("t:woodworking"));
        assert_eq!(
            p.stat("t:woodworking").unwrap().liked,
            ["Dovetails", "Chisels"]
        );
        let interests = p.interests(0.5);
        assert_eq!(interests[0].0, "t:woodworking");
        assert_eq!(interests.last().unwrap().0, "t:golf");
    }

    #[test]
    fn evidence_decays() {
        let wood = feats("woodworking", &["chisel"], "a");
        let fresh = Profile::build(&[sig(SignalKind::More, 0, wood.clone(), "x")], &[], 0);
        let old = Profile::build(
            &[sig(SignalKind::More, 0, wood.clone(), "x")],
            &[],
            (HALF_LIFE_DAYS as i64) * DAY,
        );
        let ratio = old.confidence("t:woodworking") / fresh.confidence("t:woodworking");
        assert!((ratio - 0.5).abs() < 1e-6, "{ratio}");
        // Past the maximum age, gone.
        let gone = Profile::build(&[sig(SignalKind::More, 0, wood, "x")], &[], 300 * DAY);
        assert_eq!(gone.signals, 0);
        assert_eq!(gone.pref("t:woodworking"), 0.0);
    }

    #[test]
    fn edits_override_learning() {
        let wood = feats("woodworking", &["chisel"], "a");
        let signals = vec![sig(SignalKind::More, 0, wood.clone(), "x")];
        let p = Profile::build(&signals, &[("t:woodworking".into(), EditAction::Mute)], 0);
        assert_eq!(p.pref("t:woodworking"), -1.0);
        assert!(p.muted(&wood));
        let p = Profile::build(&[], &[("t:space".into(), EditAction::Boost)], 0);
        assert!(p.pref("t:space") >= 0.5);
        assert!(p.arm("t:space").0 > 3.0);
        assert!(p.interests(1.0).iter().any(|(f, _, _)| f == "t:space"));
    }

    #[test]
    fn dwell_scales_with_length() {
        assert!(signal_value(SignalKind::Dwell, 3.0, 800) < 0.0);
        let short = signal_value(SignalKind::Dwell, 30.0, 100);
        let long_partial = signal_value(SignalKind::Dwell, 30.0, 2000);
        assert!(short > long_partial);
        assert!((signal_value(SignalKind::Dwell, 600.0, 2000) - 2.0).abs() < 1e-9);
        assert_eq!(SignalKind::parse("more"), Some(SignalKind::More));
        assert_eq!(SignalKind::parse("nope"), None);
    }

    #[test]
    fn source_stats_count_likes() {
        let f = feats("space", &["rocket"], "a");
        let signals = vec![
            sig(SignalKind::More, 0, f.clone(), "One"),
            sig(SignalKind::Save, 0, f.clone(), "Two"),
            sig(SignalKind::Open, 0, f.clone(), "Two"),
            // Read properly and 👍: still one post.
            Signal {
                value: signal_value(SignalKind::Dwell, 200.0, 300),
                ..sig(SignalKind::Dwell, 0, f.clone(), "Two")
            },
            sig(SignalKind::Less, 0, f, "Three"),
        ];
        let p = Profile::build(&signals, &[], 0);
        let s = p.source("src").unwrap();
        assert_eq!((s.liked, s.disliked, s.opened), (2, 1, 1));
    }
}
