//! Composing an edition: which candidate posts go in today's Discover paper.
//!
//! An edition both serves and tests. Each slot is either
//!
//! - **exploit**: the post the [model](crate::model) predicts best, or
//! - **explore**: a post from an interest (or source type) the model knows
//!   little about, chosen by Thompson sampling: every interest is an arm
//!   with a Beta(1 + likes, 1 + dislikes) belief; each edition draws from
//!   every arm and explores the arms with the best draws among the ones
//!   still uncertain. An interest never tried has a wide belief and gets
//!   picked sooner or later; one disliked twice is rarely tried again but
//!   never ruled out unless the user mutes it.
//!
//! The share of exploration starts high (a new reader's paper is almost
//! all tests) and falls as explicit reactions accumulate, down to a floor
//! ([`EXPLORE_FLOOR`]) so the paper keeps probing.
//!
//! Diversity: at most `max_per_source` posts from one source and
//! `max_per_topic` from one primary interest, and no source type over
//! `max_kind_share` of the paper. Every pick carries a [`Reason`].

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::features::{self, Features, KEYWORD, KIND, SOURCE, TOPIC};
use crate::model::Profile;
use crate::rng::Rng;

/// The least exploration, however much the model knows.
pub const EXPLORE_FLOOR: f64 = 0.25;
/// The most (a brand new reader).
pub const EXPLORE_CEILING: f64 = 0.9;
/// A prediction below this isn't worth exploiting (a liked source type
/// alone isn't enough).
pub const EXPLOIT_MIN: f64 = 0.1;
/// An interest with less evidence than this is "untested".
pub const UNTESTED: f64 = 1.5;
/// An interest with less evidence than this can still be explored.
pub const UNCERTAIN: f64 = 5.0;

/// A post that could go in the edition.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub post_id: i64,
    pub source_key: String,
    pub source_title: String,
    pub kind: String,
    /// Interest ids, primary first.
    pub topics: Vec<String>,
    pub features: Features,
    /// Unix seconds.
    pub published: i64,
    /// 0 to 1: how well the post did at its source (engagement relative to
    /// its source's usual), 0.5 when unknown.
    pub quality: f64,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub size: usize,
    pub max_per_source: usize,
    pub max_per_topic: usize,
    pub max_kind_share: f64,
    pub seed: u64,
    /// Unix seconds.
    pub now: i64,
    /// Overrides the share of exploration.
    pub explore: Option<f64>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            size: 24,
            max_per_source: 2,
            max_per_topic: 4,
            max_kind_share: 0.4,
            seed: 0,
            now: 0,
            explore: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Exploit,
    Explore,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exploit => "exploit",
            Self::Explore => "explore",
        }
    }
}

/// Why a post is in the edition.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// The user liked posts from this source.
    Source {
        source: String,
        liked: usize,
        example: Option<String>,
    },
    /// An interest the user likes.
    Interest {
        interest: String,
        example: Option<String>,
    },
    /// A word or name in posts the user liked.
    Keyword {
        keyword: String,
        example: Option<String>,
    },
    /// A source type the user likes.
    Kind { source_kind: String },
    /// Testing an interest never tried.
    Explore { interest: String },
    /// Testing again an interest with little or mixed evidence.
    Retest { interest: String },
    /// Testing a source type never tried.
    ExploreKind { source_kind: String },
}

impl Reason {
    /// The sentence to show. `label` names an interest id, `kind_label` a
    /// source type, plural (`podcasts`).
    pub fn text(
        &self,
        label: &dyn Fn(&str) -> String,
        kind_label: &dyn Fn(&str) -> String,
    ) -> String {
        let quoted = |t: &Option<String>| t.as_deref().map(|t| format!("“{}”", clip(t, 70)));
        match self {
            Self::Source { source, liked, .. } => match liked {
                0 | 1 => format!("You liked a post from {source}"),
                n => format!("You liked {n} posts from {source}"),
            },
            Self::Interest { interest, example } => match quoted(example) {
                Some(t) => format!("Because you liked {t}"),
                None => format!("Because you’re into {}", label(interest)),
            },
            Self::Keyword { keyword, example } => match quoted(example) {
                Some(t) => format!("More on “{keyword}”, like {t}"),
                None => format!("More on “{keyword}”"),
            },
            Self::Kind { source_kind } => format!("You enjoy {}", kind_label(source_kind)),
            Self::Explore { interest } => format!("Trying something new: {}", label(interest)),
            Self::Retest { interest } => format!("Checking again: {}", label(interest)),
            Self::ExploreKind { source_kind } => {
                format!("Trying something new: {}", kind_label(source_kind))
            }
        }
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a);
    format!("{}…", cut.trim_end_matches([',', ';', ':', '.']))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pick {
    pub post_id: i64,
    pub mode: Mode,
    pub score: f64,
    pub reason: Reason,
}

/// The share of an edition given to exploration for this profile.
pub fn explore_share(profile: &Profile) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let n = profile.explicit as f64 + 0.25 * (profile.signals - profile.explicit) as f64;
    (EXPLORE_CEILING - (EXPLORE_CEILING - EXPLORE_FLOOR) * (1.0 - (-n / 20.0).exp()))
        .clamp(EXPLORE_FLOOR, EXPLORE_CEILING)
}

struct Limits<'a> {
    opts: &'a Options,
    per_source: HashMap<&'a str, usize>,
    per_topic: HashMap<&'a str, usize>,
    per_kind: HashMap<&'a str, usize>,
    taken: HashSet<i64>,
    /// Topic and type caps off (a pool too narrow to fill an edition).
    relaxed: bool,
}

impl<'a> Limits<'a> {
    fn new(opts: &'a Options) -> Self {
        Self {
            opts,
            per_source: HashMap::new(),
            per_topic: HashMap::new(),
            per_kind: HashMap::new(),
            taken: HashSet::new(),
            relaxed: false,
        }
    }

    fn kind_cap(&self) -> usize {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let cap = (self.opts.size as f64 * self.opts.max_kind_share).ceil() as usize;
        cap.max(1)
    }

    fn fits(&self, c: &'a Candidate) -> bool {
        !self.taken.contains(&c.post_id)
            && self
                .per_source
                .get(c.source_key.as_str())
                .copied()
                .unwrap_or(0)
                < self.opts.max_per_source
            && (self.relaxed
                || c.topics.first().is_none_or(|t| {
                    self.per_topic.get(t.as_str()).copied().unwrap_or(0) < self.opts.max_per_topic
                }) && self.per_kind.get(c.kind.as_str()).copied().unwrap_or(0) < self.kind_cap())
    }

    fn take(&mut self, c: &'a Candidate) {
        self.taken.insert(c.post_id);
        *self.per_source.entry(&c.source_key).or_default() += 1;
        if let Some(t) = c.topics.first() {
            *self.per_topic.entry(t).or_default() += 1;
        }
        *self.per_kind.entry(&c.kind).or_default() += 1;
    }
}

fn freshness(c: &Candidate, now: i64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let age_days = ((now - c.published).max(0)) as f64 / 86_400.0;
    0.5f64.powf(age_days / 3.0)
}

/// Why the model likes a post, from the feature that counted most.
fn exploit_reason(profile: &Profile, c: &Candidate, because: &str) -> Reason {
    let fam = features::family(because);
    let bare = features::bare(because).to_owned();
    let example = profile.stat(because).and_then(|s| s.liked.first().cloned());
    match fam {
        SOURCE => {
            let s = profile.source(&c.source_key);
            Reason::Source {
                source: c.source_title.clone(),
                liked: s.map_or(0, |s| s.liked),
                example: s.and_then(|s| s.titles.first().cloned()),
            }
        }
        KEYWORD => Reason::Keyword {
            keyword: bare,
            example,
        },
        KIND => Reason::Kind { source_kind: bare },
        _ => Reason::Interest {
            interest: bare,
            example,
        },
    }
}

/// Picks the edition from `candidates`, best first.
pub fn compose(candidates: &[Candidate], profile: &Profile, opts: &Options) -> Vec<Pick> {
    let mut rng = Rng::new(opts.seed);
    let pool: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| !profile.muted(&c.features))
        .collect();
    if pool.is_empty() || opts.size == 0 {
        return Vec::new();
    }
    let share = opts.explore.unwrap_or_else(|| explore_share(profile));
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let want_explore = ((opts.size as f64) * share).round() as usize;
    let want_exploit = opts.size.saturating_sub(want_explore);

    // One draw per interest arm for this edition.
    let mut arms: Vec<&str> = pool
        .iter()
        .flat_map(|c| c.topics.iter().map(String::as_str))
        .collect();
    arms.sort_unstable();
    arms.dedup();
    let draws: HashMap<&str, f64> = arms
        .iter()
        .map(|t| {
            let (a, b) = profile.arm(&format!("{TOPIC}{t}"));
            (*t, rng.beta(a, b))
        })
        .collect();

    let mut limits = Limits::new(opts);
    let mut exploit: Vec<Pick> = Vec::new();
    let mut explore: Vec<Pick> = Vec::new();

    // Exploit: predicted score, nudged by the arm's draw, quality and freshness.
    let mut ranked: Vec<(&Candidate, f64, Option<String>)> = pool
        .iter()
        .map(|c| {
            let p = profile.predict(&c.features);
            let draw = c
                .topics
                .first()
                .and_then(|t| draws.get(t.as_str()))
                .copied()
                .unwrap_or(0.5);
            let s = p.score
                + 0.15 * (draw - 0.5)
                + 0.08 * c.quality
                + 0.05 * freshness(c, opts.now)
                + 0.01 * rng.uniform();
            (*c, s, p.because.filter(|_| p.score > EXPLOIT_MIN))
        })
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (c, s, because) in &ranked {
        if exploit.len() >= want_exploit {
            break;
        }
        let Some(because) = because else { continue };
        if !limits.fits(c) {
            continue;
        }
        limits.take(c);
        exploit.push(Pick {
            post_id: c.post_id,
            mode: Mode::Exploit,
            score: *s,
            reason: exploit_reason(profile, c, because),
        });
    }

    // Explore: interests the model is unsure of, best draw first; one post
    // each (two when there aren't enough interests), from the source with
    // the best-quality fresh post. One slot tries an untested source type.
    let want_explore = opts.size.saturating_sub(exploit.len());
    let mut open_arms: Vec<(&str, f64)> = arms
        .iter()
        .filter(|t| profile.confidence(&format!("{TOPIC}{t}")) < UNCERTAIN)
        .map(|t| (*t, draws[t]))
        .collect();
    open_arms.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    let best_in = |limits: &Limits<'_>, pred: &dyn Fn(&Candidate) -> bool| -> Option<&Candidate> {
        pool.iter()
            .copied()
            .filter(|c| pred(c) && limits.fits(c))
            .max_by(|a, b| {
                let sa =
                    a.quality + freshness(a, opts.now) + 0.5 * profile.predict(&a.features).score;
                let sb =
                    b.quality + freshness(b, opts.now) + 0.5 * profile.predict(&b.features).score;
                sa.total_cmp(&sb).then(b.post_id.cmp(&a.post_id))
            })
    };
    let mut kinds: Vec<&str> = pool.iter().map(|c| c.kind.as_str()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let untested_kind = kinds
        .iter()
        .copied()
        .filter(|k| profile.confidence(&format!("{KIND}{k}")) < UNTESTED)
        .min_by(|a, b| {
            profile
                .confidence(&format!("{KIND}{a}"))
                .total_cmp(&profile.confidence(&format!("{KIND}{b}")))
                .then(a.cmp(b))
        });
    if want_explore > 0
        && let Some(kind) = untested_kind
        && let Some(c) = best_in(&limits, &|c: &Candidate| c.kind == kind)
    {
        limits.take(c);
        explore.push(Pick {
            post_id: c.post_id,
            mode: Mode::Explore,
            score: 0.0,
            reason: Reason::ExploreKind {
                source_kind: kind.to_owned(),
            },
        });
    }
    for round in 0..2 {
        for (arm, _) in &open_arms {
            if explore.len() >= want_explore {
                break;
            }
            if round == 0 && limits.per_topic.contains_key(arm) {
                continue;
            }
            let Some(c) = best_in(&limits, &|c: &Candidate| {
                c.topics.first().is_some_and(|t| t == arm)
            }) else {
                continue;
            };
            limits.take(c);
            let conf = profile.confidence(&format!("{TOPIC}{arm}"));
            let interest = (*arm).to_owned();
            explore.push(Pick {
                post_id: c.post_id,
                mode: Mode::Explore,
                score: 0.0,
                reason: if conf < UNTESTED {
                    Reason::Explore { interest }
                } else {
                    Reason::Retest { interest }
                },
            });
        }
    }
    // Still short (a small pool, or every arm well known): fill with the
    // best remaining predictions, then anything that fits; at last
    // without the topic and type caps (never more per source).
    let n = ranked.len();
    for (i, (c, s, because)) in ranked.iter().chain(ranked.iter()).enumerate() {
        if i == n {
            limits.relaxed = true;
        }
        if exploit.len() + explore.len() >= opts.size {
            break;
        }
        if !limits.fits(c) {
            continue;
        }
        limits.take(c);
        let pick = match because {
            Some(b) => Pick {
                post_id: c.post_id,
                mode: Mode::Exploit,
                score: *s,
                reason: exploit_reason(profile, c, b),
            },
            None => Pick {
                post_id: c.post_id,
                mode: Mode::Explore,
                score: *s,
                reason: c.topics.first().map_or_else(
                    || Reason::ExploreKind {
                        source_kind: c.kind.clone(),
                    },
                    |t| {
                        if profile.confidence(&format!("{TOPIC}{t}")) < UNTESTED {
                            Reason::Explore {
                                interest: t.clone(),
                            }
                        } else {
                            Reason::Retest {
                                interest: t.clone(),
                            }
                        }
                    },
                ),
            },
        };
        if pick.mode == Mode::Exploit {
            exploit.push(pick);
        } else {
            explore.push(pick);
        }
    }

    // The best prediction leads; then a test every third story.
    let mut out = Vec::with_capacity(exploit.len() + explore.len());
    let mut ex = exploit.into_iter();
    let mut te = explore.into_iter();
    loop {
        let slot = out.len();
        let want_test = slot % 3 == 2 || slot == 1 && te.len() > ex.len();
        let next = if slot == 0 {
            ex.next().or_else(|| te.next())
        } else if want_test {
            te.next().or_else(|| ex.next())
        } else {
            ex.next().or_else(|| te.next())
        };
        match next {
            Some(p) => out.push(p),
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Signal, SignalKind, signal_value};

    const DAY: i64 = 86_400;
    const TOPICS: [&str; 8] = [
        "woodworking",
        "space",
        "cooking",
        "f1",
        "music",
        "history",
        "gaming",
        "finance",
    ];
    const KINDS: [&str; 3] = ["rss", "youtube", "podcast"];

    fn pool() -> Vec<Candidate> {
        let mut out = Vec::new();
        let mut id = 0;
        for (ti, t) in TOPICS.iter().enumerate() {
            for s in 0..3 {
                for p in 0..3 {
                    id += 1;
                    let kind = KINDS[(ti + s) % KINDS.len()];
                    let source = format!("{t}-{s}");
                    out.push(Candidate {
                        post_id: id,
                        source_key: source.clone(),
                        source_title: format!("{t} source {s}"),
                        kind: kind.into(),
                        topics: vec![(*t).into()],
                        features: vec![
                            (format!("t:{t}"), 1.0),
                            (format!("k:{t}word"), 1.0),
                            (format!("s:{source}"), 1.0),
                            (format!("y:{kind}"), 1.0),
                        ],
                        published: 10 * DAY - i64::from(p) * DAY,
                        quality: 0.5,
                        title: format!("{t} post {s}.{p}"),
                    });
                }
            }
        }
        out
    }

    fn like(c: &Candidate, kind: SignalKind, at: i64) -> Signal {
        Signal {
            kind,
            value: signal_value(kind, 0.0, 0),
            at,
            features: c.features.clone(),
            title: c.title.clone(),
            source: Some(c.source_key.clone()),
        }
    }

    fn opts(seed: u64) -> Options {
        Options {
            size: 20,
            seed,
            now: 10 * DAY,
            ..Options::default()
        }
    }

    fn topic_of(pool: &[Candidate], id: i64) -> String {
        pool.iter().find(|c| c.post_id == id).unwrap().topics[0].clone()
    }

    #[test]
    fn a_new_reader_gets_a_broad_test_paper() {
        let pool = pool();
        let p = Profile::default();
        let picks = compose(&pool, &p, &opts(1));
        assert_eq!(picks.len(), 20);
        let explored = picks.iter().filter(|p| p.mode == Mode::Explore).count();
        assert!(explored >= 16, "cold start is mostly tests: {explored}");
        let topics: HashSet<String> = picks.iter().map(|p| topic_of(&pool, p.post_id)).collect();
        assert_eq!(topics.len(), TOPICS.len(), "every interest gets tried");
        assert!(picks.iter().all(|p| matches!(
            p.reason,
            Reason::Explore { .. } | Reason::ExploreKind { .. }
        )));
    }

    #[test]
    fn diversity_limits_hold() {
        let pool = pool();
        // Even someone who loves one thing gets a varied paper.
        let signals: Vec<Signal> = pool
            .iter()
            .filter(|c| c.topics[0] == "space")
            .map(|c| like(c, SignalKind::More, 9 * DAY))
            .collect();
        let profile = Profile::build(&signals, &[], 10 * DAY);
        let o = opts(3);
        let picks = compose(&pool, &profile, &o);
        let mut per_source: HashMap<String, usize> = HashMap::new();
        let mut per_topic: HashMap<String, usize> = HashMap::new();
        let mut per_kind: HashMap<String, usize> = HashMap::new();
        for p in &picks {
            let c = pool.iter().find(|c| c.post_id == p.post_id).unwrap();
            *per_source.entry(c.source_key.clone()).or_default() += 1;
            *per_topic.entry(c.topics[0].clone()).or_default() += 1;
            *per_kind.entry(c.kind.clone()).or_default() += 1;
        }
        assert!(per_source.values().all(|n| *n <= o.max_per_source));
        assert!(per_topic.values().all(|n| *n <= o.max_per_topic));
        assert!(per_kind.values().all(|n| *n <= 8), "{per_kind:?}");
        let ids: HashSet<i64> = picks.iter().map(|p| p.post_id).collect();
        assert_eq!(ids.len(), picks.len(), "no duplicates");
    }

    #[test]
    fn a_narrow_pool_still_fills_the_paper() {
        // Every source the same type and interest (a pool warming up): the
        // type and topic caps give way, never the per-source one.
        let pool: Vec<Candidate> = pool()
            .into_iter()
            .map(|mut c| {
                c.kind = "rss".into();
                c.topics = vec!["space".into()];
                c
            })
            .collect();
        let o = opts(4);
        let picks = compose(&pool, &Profile::default(), &o);
        assert_eq!(picks.len(), 20);
        let mut per_source: HashMap<&str, usize> = HashMap::new();
        for p in &picks {
            let c = pool.iter().find(|c| c.post_id == p.post_id).unwrap();
            *per_source.entry(&c.source_key).or_default() += 1;
        }
        assert!(per_source.values().all(|n| *n <= o.max_per_source));
    }

    #[test]
    fn likes_are_exploited_and_dislikes_avoided() {
        let pool = pool();
        let mut signals = Vec::new();
        for c in pool
            .iter()
            .filter(|c| c.topics[0] == "woodworking" || c.topics[0] == "f1")
        {
            signals.push(like(c, SignalKind::More, 9 * DAY));
        }
        for c in pool.iter().filter(|c| c.topics[0] == "finance") {
            signals.push(like(c, SignalKind::Less, 9 * DAY));
        }
        let profile = Profile::build(&signals, &[], 10 * DAY);
        let picks = compose(&pool, &profile, &opts(5));
        let lead = topic_of(&pool, picks[0].post_id);
        assert!(
            lead == "woodworking" || lead == "f1",
            "lead is a favourite: {lead}"
        );
        assert_eq!(picks[0].mode, Mode::Exploit);
        let exploit_topics: HashSet<String> = picks
            .iter()
            .filter(|p| p.mode == Mode::Exploit)
            .map(|p| topic_of(&pool, p.post_id))
            .collect();
        assert!(
            exploit_topics.is_subset(&["woodworking".into(), "f1".into()].into()),
            "{exploit_topics:?}"
        );
        assert!(
            !picks
                .iter()
                .any(|p| topic_of(&pool, p.post_id) == "finance"),
            "a well-known dislike isn't retried"
        );
        let explored = picks.iter().filter(|p| p.mode == Mode::Explore).count();
        assert!(explored >= 4, "keeps testing: {explored}");
        assert!(
            picks
                .iter()
                .any(|p| matches!(&p.reason, Reason::Explore { .. }))
        );
    }

    #[test]
    fn muted_interests_never_appear_and_seeds_reproduce() {
        let pool = pool();
        let profile = Profile::build(
            &[],
            &[("t:space".into(), crate::model::EditAction::Mute)],
            0,
        );
        let a = compose(&pool, &profile, &opts(9));
        assert!(!a.iter().any(|p| topic_of(&pool, p.post_id) == "space"));
        let b = compose(&pool, &profile, &opts(9));
        assert_eq!(a, b);
    }

    #[test]
    fn reasons_read_well() {
        let label = |id: &str| match id {
            "f1" => "F1".to_owned(),
            other => other.to_owned(),
        };
        let kind = |k: &str| format!("{k}s");
        assert_eq!(
            Reason::Explore {
                interest: "f1".into()
            }
            .text(&label, &kind),
            "Trying something new: F1"
        );
        assert_eq!(
            Reason::Source {
                source: "Paddock".into(),
                liked: 3,
                example: None
            }
            .text(&label, &kind),
            "You liked 3 posts from Paddock"
        );
        assert_eq!(
            Reason::Interest {
                interest: "f1".into(),
                example: Some("Verstappen wins again".into())
            }
            .text(&label, &kind),
            "Because you liked “Verstappen wins again”"
        );
        assert_eq!(
            Reason::ExploreKind {
                source_kind: "podcast".into()
            }
            .text(&label, &kind),
            "Trying something new: podcasts"
        );
    }

    #[test]
    fn small_pools_fill_what_they_can() {
        let pool: Vec<Candidate> = pool().into_iter().take(5).collect();
        let picks = compose(&pool, &Profile::default(), &opts(2));
        assert!(!picks.is_empty() && picks.len() <= 5);
        assert!(compose(&[], &Profile::default(), &opts(2)).is_empty());
    }
}
