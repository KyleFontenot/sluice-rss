//! Story clustering and importance, without I/O.
//!
//! # Clustering
//!
//! Articles are compared pairwise. Each article is reduced to
//!
//! * **title tokens**: lower-cased words minus stop words (news filler such
//!   as "says", "live", "update" included), with a light plural stem;
//! * **all tokens**: title plus the feed's description;
//! * **entities**: capitalised phrases ("Gaza City", "Supreme Court") from
//!   sentence-case text, plus their last word ("Trump" for "Donald Trump").
//!   Title-cased headlines ("Trump Says He Will…") are skipped, since every
//!   word is capitalised there;
//! * **links**: the article's own address and the links in its description.
//!
//! Tokens are weighted by inverse document frequency over the articles in
//! the window (everything compared in one run), so "Trump" on a day when
//! half the articles mention him counts for little and "Eisenkot" for a lot.
//!
//! ```text
//! title  = ½ (weighted overlap coefficient + weighted Dice) of title tokens
//! body   = weighted cosine of all tokens
//! entity = shared entities / smaller entity set
//! sim    = (0.45 title + 0.30 body + 0.25 entity) × time factor
//! ```
//!
//! The time factor is 1 within 12 hours, falling linearly to 0 at 48 hours.
//! A shared link means the same story outright; fewer than two shared
//! informative tokens and no shared entity means a different one. An
//! article joins the story holding its most similar article when `sim ≥`
//! [`JOIN`]; between [`BORDERLINE`] and [`JOIN`] the pair is borderline (the
//! engine may ask an LLM "same event?"), below it starts a new story. A
//! story only takes articles within [`STORY_GAP_HOURS`] of its newest one.
//!
//! # Importance
//!
//! See [`importance`] and [`prominence`].

use std::collections::{HashMap, HashSet};

/// Profile similarity at which two stories are merged (see
/// [`Clusterer::merge_similar`]).
pub const MERGE: f64 = 0.40;
/// Similarity at which an article that joined one story also merges
/// another into it (see [`Clusterer::join`]); higher than [`JOIN`] so that
/// loosely related stories don't chain together.
pub const BRIDGE: f64 = 0.55;
/// Similarity to another article of the same outlet counts this much.
pub const SAME_OUTLET_FACTOR: f64 = 0.75;
/// Similarity at which an article joins a story.
pub const JOIN: f64 = 0.40;
/// Similarity from which a pair is worth asking an LLM about.
pub const BORDERLINE: f64 = 0.26;
/// A story stops taking articles this long after its newest one.
pub const STORY_GAP_HOURS: i64 = 36;
/// Outlets reporting within this long of a story's first article make its
/// velocity.
pub const VELOCITY_HOURS: i64 = 3;
/// Half-life of a story's importance after its last update.
pub const RECENCY_HALF_LIFE_HOURS: f64 = 12.0;
/// How much more a story fully covered by home-region feeds weighs.
pub const HOME_WEIGHT: f64 = 0.35;

const HOUR: i64 = 3600;

/// One outlet's article, as clustering sees it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Article {
    /// Unique key (the channel's guid for it).
    pub key: String,
    /// Outlet id.
    pub outlet: String,
    /// The feed's region (`world`, `us`, `politics`).
    pub region: String,
    pub title: String,
    /// Plain-text description.
    pub text: String,
    pub url: String,
    /// Unix seconds.
    pub published: i64,
    /// Links found in the description.
    pub links: Vec<String>,
}

const STOP: &[&str] = &[
    "a", "about", "above", "across", "after", "again", "against", "ago", "all", "almost", "also",
    "am", "amid", "among", "an", "and", "another", "any", "are", "around", "as", "at", "back",
    "be", "been", "before", "behind", "being", "between", "both", "breaking", "but", "by", "can",
    "could", "did", "do", "does", "down", "during", "each", "even", "ever", "every", "few",
    "first", "for", "from", "further", "get", "gets", "had", "has", "have", "he", "her", "here",
    "his", "how", "i", "if", "in", "into", "is", "it", "its", "just", "last", "latest", "live",
    "make", "makes", "many", "may", "me", "more", "most", "much", "must", "my", "near", "new",
    "news", "next", "no", "not", "now", "of", "off", "on", "once", "one", "only", "or", "other",
    "our", "out", "over", "own", "people", "report", "reports", "said", "same", "say", "says",
    "see", "she", "should", "so", "some", "still", "such", "take", "than", "that", "the", "their",
    "them", "then", "there", "these", "they", "this", "those", "three", "through", "to", "today",
    "too", "two", "under", "until", "up", "update", "updates", "us", "use", "very", "video", "via",
    "was", "watch", "way", "we", "week", "were", "what", "when", "where", "which", "while", "who",
    "why", "will", "with", "would", "year", "years", "yet", "you", "your", "told", "set", "day",
    "days", "time", "while", "want", "wants", "call", "calls", "called", "come", "comes", "go",
    "goes", "going", "know", "like", "look", "looks", "made", "part", "plan", "plans", "put", "s",
    "t", "former", "top", "big", "key", "major",
];

fn is_stop(word: &str) -> bool {
    STOP.contains(&word)
}

/// A light stem: plural and possessive endings.
fn stem(word: &str) -> String {
    let w = word.trim_end_matches("'s").trim_end_matches("’s");
    if w.len() > 4 && w.ends_with("ies") {
        return format!("{}y", &w[..w.len() - 3]);
    }
    if w.len() > 4 && w.ends_with('s') && !w.ends_with("ss") && !w.ends_with("us") {
        return w[..w.len() - 1].to_owned();
    }
    w.to_owned()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .map(|w| w.trim_matches(|c| c == '\'' || c == '’'))
        .filter(|w| !w.is_empty())
}

/// Informative, normalised words of `text`.
pub fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for w in words(text) {
        let lower = w.to_lowercase();
        let s = stem(&lower);
        if is_stop(&lower) || is_stop(&s) {
            continue;
        }
        let digits = s.chars().all(|c| c.is_ascii_digit());
        if (digits && s.len() < 2) || (!digits && s.chars().count() < 3) {
            continue;
        }
        out.push(s);
    }
    out
}

fn capitalised(w: &str) -> bool {
    w.chars().next().is_some_and(char::is_uppercase)
}

/// Whether most words of `text` are capitalised (a Title Case headline).
fn title_case(text: &str) -> bool {
    let ws: Vec<&str> = words(text).filter(|w| w.chars().count() > 3).collect();
    ws.len() >= 3 && ws.iter().filter(|w| capitalised(w)).count() * 10 >= ws.len() * 7
}

/// Capitalised phrases of `text` (see the module docs), normalised.
pub fn entities(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for sentence in text.split(['.', '!', '?', ':', ';', '"', '“', '”', '(', ')', '\n']) {
        let mut phrase: Vec<String> = Vec::new();
        let mut flush = |phrase: &mut Vec<String>| {
            if !phrase.is_empty() {
                let last = phrase.last().cloned().unwrap_or_default();
                if phrase.len() > 1 {
                    out.push(phrase.join(" "));
                }
                if !is_stop(&last) && last.chars().count() >= 3 {
                    out.push(last);
                }
                phrase.clear();
            }
        };
        for (i, w) in words(sentence).enumerate() {
            let lower = stem(&w.to_lowercase());
            // A capitalised first word is just the start of the sentence,
            // unless it's a name we can't tell apart: keep it if not a stop word.
            if capitalised(w) && !(i == 0 && is_stop(&lower)) && !is_stop(&lower) {
                phrase.push(lower);
            } else {
                flush(&mut phrase);
            }
        }
        flush(&mut phrase);
    }
    out.sort();
    out.dedup();
    out
}

/// An address without scheme, `www.`, query or trailing slash.
fn link_key(url: &str) -> String {
    let u = url.split(['?', '#']).next().unwrap_or(url);
    let u = u
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.");
    u.trim_end_matches('/').to_lowercase()
}

fn link_key_of(f: &Features) -> String {
    f.own.clone()
}

/// The host of an address, without `www.`.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.trim_start_matches("www.")
}

#[derive(Debug, Clone)]
struct Features {
    title: HashSet<String>,
    all: HashSet<String>,
    entities: HashSet<String>,
    links: HashSet<String>,
    /// The article's own address, as a link key.
    own: String,
    outlet: String,
    published: i64,
}

/// Tokens plus the pairs of neighbouring tokens ("red cross", "library
/// foundation"): a shared pair is much stronger evidence than two shared
/// words.
fn with_pairs(tokens: Vec<String>) -> HashSet<String> {
    let pairs: Vec<String> = tokens
        .windows(2)
        .map(|w| format!("{} {}", w[0], w[1]))
        .collect();
    tokens.into_iter().chain(pairs).collect()
}

fn features(a: &Article) -> Features {
    let title = with_pairs(tokens(&a.title));
    let mut all = title.clone();
    all.extend(with_pairs(tokens(&a.text)));
    let mut ents: HashSet<String> = if title_case(&a.title) {
        HashSet::new()
    } else {
        entities(&a.title).into_iter().collect()
    };
    ents.extend(entities(&a.text));
    // Links to the outlet's own site are navigation and promotion ("get
    // the app"), not sources.
    let own_host = host(&a.url);
    let mut links: HashSet<String> = a
        .links
        .iter()
        .filter(|l| host(l) != own_host)
        .map(|l| link_key(l))
        .collect();
    links.insert(link_key(&a.url));
    links.retain(|l| !l.is_empty());
    Features {
        title,
        all,
        entities: ents,
        links,
        own: link_key(&a.url),
        outlet: a.outlet.clone(),
        published: a.published,
    }
}

/// Inverse document frequencies over a set of articles.
#[derive(Debug, Clone, Default)]
struct Idf {
    df: HashMap<String, usize>,
    /// Articles each link appears in.
    links: HashMap<String, usize>,
    n: usize,
}

impl Idf {
    fn add(&mut self, f: &Features) {
        self.n += 1;
        for t in f.all.iter().chain(f.entities.iter()) {
            *self.df.entry(t.clone()).or_default() += 1;
        }
        for l in &f.links {
            *self.links.entry(l.clone()).or_default() += 1;
        }
    }

    /// A link few articles share: one story's source, not boilerplate.
    fn rare_link(&self, l: &str) -> bool {
        self.links.get(l).copied().unwrap_or(0) <= 4
    }

    fn weight(&self, t: &str) -> f64 {
        let df = self.df.get(t).copied().unwrap_or(0) as f64;
        (((self.n as f64) + 1.0) / (df + 0.5)).ln().max(0.1)
    }

    fn sum(&self, set: &HashSet<String>) -> f64 {
        set.iter().map(|t| self.weight(t)).sum()
    }
}

/// The parts similarity is made of (see the module docs).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Parts {
    pub title: f64,
    pub body: f64,
    pub entity: f64,
    /// Total weight of the rare tokens and pairs both share, saturating:
    /// `1 - exp(-shared / EVIDENCE_SCALE)`.
    pub evidence: f64,
    pub time: f64,
    /// Same address, or a rare source both cite.
    pub link: bool,
}

/// Tokens at least this rare count as evidence.
const EVIDENCE_MIN_WEIGHT: f64 = 2.0;
/// Shared rare weight at which evidence reaches 63%.
const EVIDENCE_SCALE: f64 = 18.0;

fn parts(a: &Features, b: &Features, idf: &Idf) -> Parts {
    let mut p = Parts::default();
    // The same address, or two outlets citing the same rare source. One
    // outlet's articles share its boilerplate links.
    let same_address = a.links.contains(&link_key_of(b)) || b.links.contains(&link_key_of(a));
    p.link = same_address
        || (a.outlet != b.outlet && a.links.intersection(&b.links).any(|l| idf.rare_link(l)));
    let dt = (a.published - b.published).abs() as f64 / HOUR as f64;
    p.time = if dt <= 12.0 {
        1.0
    } else {
        (1.0 - (dt - 12.0) / 36.0).max(0.0)
    };
    let shared: HashSet<&String> = a.all.intersection(&b.all).collect();
    let informative = shared.iter().filter(|t| idf.weight(t) >= 1.0).count();
    let shared_entities = a.entities.intersection(&b.entities).count();
    if informative < 2 && shared_entities == 0 {
        return p;
    }
    let title_shared: f64 = a.title.intersection(&b.title).map(|t| idf.weight(t)).sum();
    let (ta, tb) = (idf.sum(&a.title), idf.sum(&b.title));
    if ta > 0.0 && tb > 0.0 {
        p.title = 0.5 * (title_shared / ta.min(tb) + 2.0 * title_shared / (ta + tb));
    }
    let all_shared: f64 = shared.iter().map(|t| idf.weight(t)).sum();
    let (aa, ab) = (idf.sum(&a.all), idf.sum(&b.all));
    if aa > 0.0 && ab > 0.0 {
        p.body = all_shared / (aa * ab).sqrt();
    }
    let smaller = a.entities.len().min(b.entities.len());
    if smaller > 0 {
        // A single shared entity among many is weak evidence.
        p.entity = (shared_entities as f64 / smaller.max(2) as f64).min(1.0);
    }
    let rare: f64 = shared
        .iter()
        .map(|t| idf.weight(t))
        .filter(|w| *w >= EVIDENCE_MIN_WEIGHT)
        .sum();
    p.evidence = 1.0 - (-rare / EVIDENCE_SCALE).exp();
    p
}

/// Similarity of two articles (see the module docs).
fn similarity(a: &Features, b: &Features, idf: &Idf) -> f64 {
    let p = parts(a, b, idf);
    if p.link {
        return 1.0;
    }
    (W_TITLE * p.title + W_BODY * p.body + W_ENTITY * p.entity + W_EVIDENCE * p.evidence) * p.time
}

const W_TITLE: f64 = 0.30;
const W_BODY: f64 = 0.15;
const W_ENTITY: f64 = 0.20;
const W_EVIDENCE: f64 = 0.35;

/// A story being built: its articles, oldest first.
#[derive(Debug, Clone)]
pub struct Cluster {
    /// The stored story's id, `None` for a story formed in this run.
    pub id: Option<i64>,
    pub members: Vec<Article>,
    feats: Vec<Features>,
}

impl Cluster {
    /// Unix seconds of the newest article.
    pub fn last(&self) -> i64 {
        self.members.iter().map(|m| m.published).max().unwrap_or(0)
    }
}

/// The best story for an article.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    /// Index into [`Clusterer::clusters`].
    pub cluster: usize,
    /// The member most similar to the article.
    pub member: usize,
    pub score: f64,
}

/// Assigns articles to stories, one at a time.
#[derive(Debug, Clone, Default)]
pub struct Clusterer {
    idf: Idf,
    pub clusters: Vec<Cluster>,
    /// Every merge so far, `(kept, absorbed)`: an absorbed story is left
    /// without members.
    pub merges: Vec<(usize, usize)>,
    /// Stories that took an article in this run (new ones included).
    changed: HashSet<usize>,
}

impl Clusterer {
    /// Starts from existing stories; `incoming` are the articles about to be
    /// assigned (they count for the token weights too).
    pub fn new(existing: Vec<(Option<i64>, Vec<Article>)>, incoming: &[Article]) -> Self {
        let mut idf = Idf::default();
        let mut clusters = Vec::new();
        for (id, mut members) in existing {
            members.sort_by(|a, b| (a.published, &a.key).cmp(&(b.published, &b.key)));
            let feats: Vec<Features> = members.iter().map(features).collect();
            for f in &feats {
                idf.add(f);
            }
            clusters.push(Cluster { id, members, feats });
        }
        for a in incoming {
            idf.add(&features(a));
        }
        Self {
            idf,
            clusters,
            merges: Vec::new(),
            changed: HashSet::new(),
        }
    }

    /// The parts of two articles' similarity (for tuning).
    pub fn parts(&self, a: &Article, b: &Article) -> Parts {
        parts(&features(a), &features(b), &self.idf)
    }

    /// Similarity of two articles with this clusterer's token weights.
    pub fn similarity(&self, a: &Article, b: &Article) -> f64 {
        similarity(&features(a), &features(b), &self.idf)
    }

    /// The most similar story for `a`, if any shares anything with it.
    pub fn best(&self, a: &Article) -> Option<Match> {
        self.matches(a).into_iter().next()
    }

    /// For every story sharing anything with `a`, its most similar member;
    /// most similar story first.
    pub fn matches(&self, a: &Article) -> Vec<Match> {
        self.matches_among(a, |_| true)
    }

    /// [`Clusterer::matches`] among the stories `consider` accepts.
    fn matches_among(&self, a: &Article, consider: impl Fn(usize) -> bool) -> Vec<Match> {
        let f = features(a);
        let mut out: Vec<Match> = Vec::new();
        for (ci, c) in self.clusters.iter().enumerate() {
            if c.members.is_empty() || !consider(ci) {
                continue;
            }
            let first = c.members.first().map_or(0, |m| m.published);
            if a.published > c.last() + STORY_GAP_HOURS * HOUR
                || a.published < first - STORY_GAP_HOURS * HOUR
            {
                continue;
            }
            let mut best: Option<Match> = None;
            for (mi, m) in c.feats.iter().enumerate() {
                let mut score = similarity(&f, m, &self.idf);
                // One outlet's articles share boilerplate and house style.
                if c.members[mi].outlet == a.outlet && score < 1.0 {
                    score *= SAME_OUTLET_FACTOR;
                }
                if score > 0.0 && best.is_none_or(|b| score > b.score) {
                    best = Some(Match {
                        cluster: ci,
                        member: mi,
                        score,
                    });
                }
            }
            out.extend(best);
        }
        out.sort_by(|x, y| y.score.total_cmp(&x.score).then(x.cluster.cmp(&y.cluster)));
        out
    }

    /// The stories `a` should go to: the best at [`JOIN`] or more, then
    /// those at [`BRIDGE`] or more. A round-up ("News Wrap", "… and more
    /// top headlines") covers several events and joins none.
    pub fn targets(&self, a: &Article) -> (Option<usize>, Vec<usize>) {
        if is_roundup(&a.title) {
            return (None, Vec::new());
        }
        let matches = self.matches(a);
        let target = matches
            .first()
            .filter(|m| m.score >= JOIN)
            .map(|m| m.cluster);
        let bridged = matches
            .iter()
            .skip(1)
            .filter(|m| target.is_some() && m.score >= BRIDGE)
            .map(|m| m.cluster)
            .collect();
        (target, bridged)
    }

    /// Moves every article of story `gone` into story `keep`.
    pub fn absorb(&mut self, keep: usize, gone: usize) {
        if keep == gone || keep >= self.clusters.len() || gone >= self.clusters.len() {
            return;
        }
        let members = std::mem::take(&mut self.clusters[gone].members);
        self.clusters[gone].feats.clear();
        for m in members {
            self.push(Some(keep), m);
        }
        self.merges.push((keep, gone));
    }

    /// Adds `a` to story `target` (or a new one), then merges into it the
    /// other stories `a` also joins at [`JOIN`]: an article bridging two
    /// stories shows they are one. The oldest story is kept. Returns the
    /// story's index.
    pub fn join(&mut self, target: Option<usize>, bridged: &[usize], a: Article) -> usize {
        let mut keep = self.push(target, a);
        for &other in bridged {
            if other == keep
                || self
                    .clusters
                    .get(other)
                    .is_none_or(|c| c.members.is_empty())
            {
                continue;
            }
            let (k, g) = if self.clusters[other].members[0].published
                < self.clusters[keep].members[0].published
            {
                (other, keep)
            } else {
                (keep, other)
            };
            self.absorb(k, g);
            keep = k;
        }
        keep
    }

    /// Adds `a` to story `cluster`, or to a new story when `None`. Returns
    /// the story's index.
    pub fn push(&mut self, cluster: Option<usize>, a: Article) -> usize {
        let f = features(&a);
        match cluster.filter(|c| *c < self.clusters.len()) {
            Some(ci) => {
                let c = &mut self.clusters[ci];
                let at = c
                    .members
                    .partition_point(|m| (m.published, &m.key) <= (a.published, &a.key));
                c.members.insert(at, a);
                c.feats.insert(at, f);
                self.changed.insert(ci);
                ci
            }
            None => {
                self.clusters.push(Cluster {
                    id: None,
                    members: vec![a],
                    feats: vec![f],
                });
                self.changed.insert(self.clusters.len() - 1);
                self.clusters.len() - 1
            }
        }
    }

    /// Assigns `articles` (oldest first) without asking anyone: joins at
    /// [`JOIN`], otherwise a new story. Returns each article's story index.
    pub fn run(&mut self, mut articles: Vec<Article>) -> Vec<usize> {
        articles.sort_by(|a, b| (a.published, &a.key).cmp(&(b.published, &b.key)));
        articles
            .into_iter()
            .map(|a| {
                let (target, bridged) = self.targets(&a);
                self.join(target, &bridged, a)
            })
            .collect()
    }

    /// A story's profile: how many of its articles carry each title token
    /// or entity.
    fn profile(&self, c: &Cluster) -> HashMap<String, f64> {
        let mut p: HashMap<String, f64> = HashMap::new();
        for f in &c.feats {
            for t in f.title.iter().chain(f.entities.iter()) {
                *p.entry(t.clone()).or_default() += 1.0;
            }
        }
        for (t, v) in &mut p {
            *v *= self.idf.weight(t);
        }
        p
    }

    /// Merges stories that turn out to be one: phases of an event reported
    /// apart ("X to meet Y", "X meets Y", "X and Y discuss Z") whose single
    /// articles were not similar enough. Two stories merge when the cosine
    /// of their profiles (title tokens and entities, counted over members,
    /// IDF-weighted) is at least [`MERGE`], both have at least two articles
    /// (a single article only ever joins through [`Clusterer::best`]), and their spans are within
    /// [`STORY_GAP_HOURS`]. The older story absorbs the newer; an absorbed
    /// story is left without members. Returns `(kept, absorbed)` pairs.
    pub fn merge_similar(&mut self) -> Vec<(usize, usize)> {
        let mut merges = Vec::new();
        // A lone article that came before its story's others: it would
        // join the story now.
        for i in 0..self.clusters.len() {
            if self.clusters[i].members.len() != 1 || is_roundup(&self.clusters[i].members[0].title)
            {
                continue;
            }
            // Pairs of stories neither of which changed were looked at
            // when they last did.
            let fresh = self.changed.contains(&i);
            let a = self.clusters[i].members[0].clone();
            let target = self
                .matches_among(&a, |c| c != i && (fresh || self.changed.contains(&c)))
                .into_iter()
                .find(|m| m.score >= JOIN)
                .map(|m| m.cluster);
            if let Some(t) = target.filter(|t| self.clusters[*t].members.len() >= 2) {
                let (keep, gone) = if self.clusters[i].members[0].published
                    < self.clusters[t].members[0].published
                {
                    (i, t)
                } else {
                    (t, i)
                };
                self.absorb(keep, gone);
                merges.push((keep, gone));
            }
        }
        loop {
            // Only stories of two or more articles take part.
            let profiles: Vec<HashMap<String, f64>> = self
                .clusters
                .iter()
                .map(|c| {
                    if c.members.len() >= 2 {
                        self.profile(c)
                    } else {
                        HashMap::new()
                    }
                })
                .collect();
            let norms: Vec<f64> = profiles
                .iter()
                .map(|p| p.values().map(|v| v * v).sum::<f64>().sqrt())
                .collect();
            let mut best: Option<(f64, usize, usize)> = None;
            for i in 0..self.clusters.len() {
                let (ci, ni) = (&self.clusters[i], self.clusters[i].members.len());
                if ni == 0 || norms[i] == 0.0 {
                    continue;
                }
                for j in i + 1..self.clusters.len() {
                    let (cj, nj) = (&self.clusters[j], self.clusters[j].members.len());
                    if nj == 0 || norms[j] == 0.0 || ni.min(nj) < 2 {
                        continue;
                    }
                    let gap = STORY_GAP_HOURS * HOUR;
                    let (fi, fj) = (ci.members[0].published, cj.members[0].published);
                    if fi > cj.last() + gap || fj > ci.last() + gap {
                        continue;
                    }
                    let dot: f64 = profiles[i]
                        .iter()
                        .filter_map(|(t, v)| profiles[j].get(t).map(|w| v * w))
                        .sum();
                    let sim = dot / (norms[i] * norms[j]);
                    if sim >= MERGE && best.is_none_or(|b| sim > b.0) {
                        best = Some((sim, i, j));
                    }
                }
            }
            let Some((_, i, j)) = best else {
                return merges;
            };
            let (keep, gone) = if (self.clusters[j].members[0].published, j)
                < (self.clusters[i].members[0].published, i)
            {
                (j, i)
            } else {
                (i, j)
            };
            self.absorb(keep, gone);
            merges.push((keep, gone));
        }
    }

    /// The member whose headline best stands for the story: the most
    /// similar to the others (a centroid), avoiding questions, "live"
    /// pages and very short or long titles.
    pub fn lead(&self, cluster: usize) -> usize {
        let Some(c) = self.clusters.get(cluster) else {
            return 0;
        };
        let mut best = (f64::NEG_INFINITY, 0);
        for (i, (m, f)) in c.members.iter().zip(&c.feats).enumerate() {
            let centrality: f64 = c
                .feats
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, g)| similarity(f, g, &self.idf))
                .sum();
            let score = centrality + headline_quality(&m.title);
            if score > best.0 {
                best = (score, i);
            }
        }
        best.1
    }
}

/// A news round-up rather than one story.
pub fn is_roundup(title: &str) -> bool {
    let lower = title.to_lowercase();
    [
        "news wrap",
        "top headlines",
        "morning briefing",
        "evening briefing",
        "what to know today",
        "the week in",
        "news quiz",
        "in pictures",
        "week in pictures",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

/// A bonus or penalty for a headline's form.
fn headline_quality(title: &str) -> f64 {
    let t = title.trim();
    let lower = t.to_lowercase();
    let mut q = 0.0;
    if t.ends_with('?') {
        q -= 0.6;
    }
    if [
        "live",
        "watch",
        "opinion",
        "analysis",
        "photos",
        "video",
        "explainer",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
    {
        q -= 0.8;
    }
    let len = t.chars().count();
    if !(30..=110).contains(&len) {
        q -= 0.3;
    }
    if t.contains('|') {
        q -= 0.2;
    }
    q
}

/// What importance is computed from.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    /// Distinct outlets.
    pub outlets: usize,
    /// Distinct outlets within [`VELOCITY_HOURS`] of the first article.
    pub velocity: usize,
    /// Unix seconds of the first and the newest article.
    pub first: i64,
    pub last: i64,
    /// Share of the outlets that covered it in a home-region feed.
    pub home_share: f64,
    /// Regions of the feeds that carried it, sorted.
    pub regions: Vec<String>,
}

/// Whether a feed region counts as the reader's home region.
pub fn is_home(region: &str, home: &str) -> bool {
    region == home || (home == "us" && region == "politics")
}

/// Coverage statistics of a story.
pub fn stats(members: &[Article], home: &str) -> Stats {
    let first = members.iter().map(|m| m.published).min().unwrap_or(0);
    let last = members.iter().map(|m| m.published).max().unwrap_or(0);
    let outlets: HashSet<&str> = members.iter().map(|m| m.outlet.as_str()).collect();
    let early: HashSet<&str> = members
        .iter()
        .filter(|m| m.published - first <= VELOCITY_HOURS * HOUR)
        .map(|m| m.outlet.as_str())
        .collect();
    let home_outlets: HashSet<&str> = members
        .iter()
        .filter(|m| is_home(&m.region, home))
        .map(|m| m.outlet.as_str())
        .collect();
    let mut regions: Vec<String> = members.iter().map(|m| m.region.clone()).collect();
    regions.sort();
    regions.dedup();
    Stats {
        outlets: outlets.len(),
        velocity: early.len(),
        first,
        last,
        home_share: if outlets.is_empty() {
            0.0
        } else {
            home_outlets.len() as f64 / outlets.len() as f64
        },
        regions,
    }
}

/// How important a story is now:
///
/// ```text
/// (outlets + ½ × velocity) × (1 + HOME_WEIGHT × home_share) × ½^(hours since last update / 12)
/// ```
///
/// Coverage breadth dominates; a story many outlets picked up within its
/// first hours gets up to half as much again; a story the home region's
/// feeds carry weighs up to 35% more; and it fades with a 12-hour half-life
/// once nobody reports anything new.
pub fn importance(s: &Stats, now: i64) -> f64 {
    let age = (now - s.last).max(0) as f64 / HOUR as f64;
    let recency = 0.5f64.powf(age / RECENCY_HALF_LIFE_HOURS);
    (s.outlets as f64 + 0.5 * s.velocity as f64) * (1.0 + HOME_WEIGHT * s.home_share) * recency
}

/// The velocity that makes a story a top story whatever its outlet count:
/// three quarters of the threshold (at least 3) within the first hours.
pub fn velocity_spike(min_outlets_for_top: u32) -> usize {
    ((min_outlets_for_top as usize * 3).div_ceil(4)).max(3)
}

/// A top story: covered by at least `min_outlets_for_top` outlets, or by
/// many within its first hours (a velocity spike).
pub fn is_top(s: &Stats, min_outlets_for_top: u32) -> bool {
    s.outlets >= min_outlets_for_top.max(1) as usize
        || s.velocity >= velocity_spike(min_outlets_for_top)
}

/// Hours a top story keeps prominence 3, then 2, after its last update.
pub const TOP_FRESH_HOURS: i64 = 12;
pub const TOP_STALE_HOURS: i64 = 24;

/// The entry's prominence: 3 for a top story updated within 12 hours, 2
/// within 24 hours, 1 for an older top story or any story at least two
/// outlets cover, else 0.
pub fn prominence(s: &Stats, min_outlets_for_top: u32, now: i64) -> u8 {
    let age = now - s.last;
    if is_top(s, min_outlets_for_top) {
        if age <= TOP_FRESH_HOURS * HOUR {
            3
        } else if age <= TOP_STALE_HOURS * HOUR {
            2
        } else {
            1
        }
    } else if s.outlets >= 2 {
        1
    } else {
        0
    }
}

/// Most stories at prominence 2 or more at once: on a big news day many
/// stories pass the outlet threshold; only the most important stay "front
/// page", the others drop to 1.
pub const MAX_TOP: usize = 6;

/// Caps prominence over a set of stories: given `(importance, prominence)`
/// per story, the [`MAX_TOP`] most important keep theirs, the rest of the
/// prominent ones get 1. Ties keep the earlier story.
pub fn cap_prominence(stories: &[(f64, u8)]) -> Vec<u8> {
    let mut order: Vec<usize> = (0..stories.len()).filter(|i| stories[*i].1 >= 2).collect();
    order.sort_by(|a, b| stories[*b].0.total_cmp(&stories[*a].0).then(a.cmp(b)));
    let keep: HashSet<usize> = order.into_iter().take(MAX_TOP).collect();
    stories
        .iter()
        .enumerate()
        .map(|(i, (_, p))| if *p >= 2 && !keep.contains(&i) { 1 } else { *p })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_drop_filler_and_stem() {
        assert_eq!(
            tokens("Live updates: Trump's talks with Israeli leaders says 47 killed"),
            ["trump", "talk", "israeli", "leader", "47", "killed"]
        );
    }

    #[test]
    fn entities_from_sentence_case_only() {
        let e = entities("Israeli Prime Minister Gadi Eisenkot met Donald Trump in Washington.");
        assert!(e.iter().any(|x| x.contains("gadi eisenkot")), "{e:?}");
        assert!(e.contains(&"trump".to_owned()));
        assert!(e.contains(&"washington".to_owned()));
        assert!(title_case(
            "Trump Says He Will Meet Israeli Leader In Washington"
        ));
        assert!(!title_case(
            "Trump says he will meet Israeli leader in Washington"
        ));
    }

    #[test]
    fn prominence_levels() {
        let s = |outlets, velocity, last| Stats {
            outlets,
            velocity,
            first: 0,
            last,
            home_share: 0.0,
            regions: vec![],
        };
        let now = 100 * HOUR;
        assert_eq!(prominence(&s(3, 1, now), 3, now), 3);
        assert_eq!(prominence(&s(3, 1, now - 20 * HOUR), 3, now), 2);
        assert_eq!(prominence(&s(3, 1, now - 30 * HOUR), 3, now), 1);
        assert_eq!(prominence(&s(2, 2, now), 3, now), 1);
        assert_eq!(prominence(&s(1, 1, now), 3, now), 0);
        // A spike: 4 outlets within the first hours with a threshold of 5.
        assert_eq!(prominence(&s(4, 4, now), 5, now), 3);
        assert_eq!(prominence(&s(4, 3, now), 5, now), 1);
    }

    #[test]
    fn cap_keeps_the_most_important() {
        let mut v: Vec<(f64, u8)> = (0..10).map(|i| (i as f64, 3)).collect();
        v.push((100.0, 1));
        let capped = cap_prominence(&v);
        assert_eq!(capped.iter().filter(|p| **p >= 2).count(), MAX_TOP);
        assert_eq!(capped[9], 3);
        assert_eq!(capped[0], 1);
        assert_eq!(capped[10], 1);
    }
}
