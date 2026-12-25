//! What a post is about, as features the interest model learns weights for.
//!
//! Four families, by prefix:
//!
//! - `t:<interest>`: the interests (topics) of the post's source, from the
//!   catalog (`t:woodworking`). These are the arms the edition composer
//!   explores, and the interests the user sees named.
//! - `k:<keyword>`: informative words and names of the post itself, found
//!   with the same tokeniser World News clusters with (stop words out,
//!   light stemming, capitalised phrases as entities), weighted by TF-IDF
//!   over the candidate pool.
//! - `s:<source>`: the source itself, so liking a few of its posts makes
//!   the next ones likelier and leads to a follow suggestion.
//! - `y:<kind>`: the source type (`youtube`, `podcast`, `lemmy`...).
//!
//! Weights within each family add up to 1, so a post with many keywords
//! doesn't count for more than one with few.

use std::collections::HashMap;

use sluice_channels::worldnews::cluster::{entities, tokens};

pub const TOPIC: &str = "t:";
pub const KEYWORD: &str = "k:";
pub const SOURCE: &str = "s:";
pub const KIND: &str = "y:";

/// The weight of the source-type feature.
pub const KIND_WEIGHT: f64 = 0.4;
/// Keywords kept per post.
pub const KEYWORDS_PER_POST: usize = 12;
/// Keywords used as features after IDF weighting.
const KEYWORD_FEATURES: usize = 8;

/// Words that say what kind of page it is rather than what it's about.
const BOILERPLATE: &[&str] = &[
    "http",
    "https",
    "www",
    "com",
    "org",
    "net",
    "html",
    "read",
    "continue",
    "comment",
    "comments",
    "post",
    "posted",
    "link",
    "click",
    "subscribe",
    "newsletter",
    "episode",
    "video",
    "podcast",
    "blog",
    "article",
    "share",
    "image",
    "photo",
    "point",
    "thread",
    "reply",
    "via",
    "amp",
    "nbsp",
    "here",
    "thing",
    "really",
    "think",
    "good",
    "great",
    "best",
    "lot",
    "want",
    "need",
    "feel",
    "free",
    "full",
    "show",
    "find",
    "using",
    "used",
    "work",
    "works",
    "help",
    "let",
    "got",
    "getting",
    "become",
    "would've",
    "it's",
    "i'm",
    "don't",
    "can't",
    "that's",
    "there's",
    "you're",
    "we're",
    "they're",
    "i've",
    "isn't",
    "doesn't",
    "didn't",
    "won't",
    "submitted",
    "upvote",
    "points",
    "permalink",
    "source",
    "sponsor",
    "sponsored",
    "patreon",
];

fn boring(word: &str) -> bool {
    BOILERPLATE.contains(&word) || word.chars().all(|c| c.is_ascii_digit())
}

/// The keywords of a post: title words count twice, then the first few
/// hundred words of its text; multi-word names (`formula one`) too. Most
/// frequent first, at most [`KEYWORDS_PER_POST`].
pub fn keywords(title: &str, text: &str) -> Vec<String> {
    let text: String = text
        .split_whitespace()
        .take(400)
        .collect::<Vec<_>>()
        .join(" ");
    let mut counts: HashMap<String, (f64, usize)> = HashMap::new();
    let mut order = 0usize;
    let mut add = |w: String, n: f64, counts: &mut HashMap<String, (f64, usize)>| {
        if boring(&w) {
            return;
        }
        let e = counts.entry(w).or_insert((0.0, order));
        e.0 += n;
        order += 1;
    };
    for t in tokens(title) {
        add(t, 2.0, &mut counts);
    }
    for t in tokens(&text) {
        add(t, 1.0, &mut counts);
    }
    for e in entities(title).into_iter().chain(entities(&text)) {
        if e.contains(' ') && e.split(' ').count() <= 3 {
            add(e, 1.5, &mut counts);
        }
    }
    let mut list: Vec<(String, (f64, usize))> = counts.into_iter().collect();
    list.sort_by(|a, b| b.1.0.total_cmp(&a.1.0).then(a.1.1.cmp(&b.1.1)));
    list.into_iter()
        .take(KEYWORDS_PER_POST)
        .map(|(w, _)| w)
        .collect()
}

/// Document frequencies of keywords over a pool of posts.
#[derive(Debug, Clone, Default)]
pub struct Idf {
    df: HashMap<String, usize>,
    n: usize,
}

impl Idf {
    pub fn from_docs<'a>(docs: impl IntoIterator<Item = &'a [String]>) -> Self {
        let mut idf = Self::default();
        for doc in docs {
            idf.n += 1;
            for k in doc {
                *idf.df.entry(k.clone()).or_default() += 1;
            }
        }
        idf
    }

    pub fn weight(&self, keyword: &str) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let df = self.df.get(keyword).copied().unwrap_or(0) as f64;
        #[allow(clippy::cast_precision_loss)]
        let n = self.n as f64;
        // A word in nearly every post says little; one in a single post
        // can't generalise either, so it is damped a little.
        let w = ((n + 1.0) / (df + 0.5)).ln().max(0.1);
        if df <= 1.0 { w * 0.6 } else { w }
    }
}

/// A feature vector: (name, weight) pairs.
pub type Features = Vec<(String, f64)>;

/// The features of a post (see the module docs).
pub fn post_features(
    topics: &[String],
    kind: &str,
    source_key: &str,
    keywords: &[String],
    idf: &Idf,
) -> Features {
    let mut out: Features = Vec::new();
    if !topics.is_empty() {
        // The primary interest counts most.
        let weights: Vec<f64> = (0..topics.len())
            .map(|i| if i == 0 { 2.0 } else { 1.0 })
            .collect();
        let sum: f64 = weights.iter().sum();
        for (t, w) in topics.iter().zip(weights) {
            out.push((format!("{TOPIC}{t}"), w / sum));
        }
    }
    let mut kws: Vec<(&String, f64)> = keywords.iter().map(|k| (k, idf.weight(k))).collect();
    kws.sort_by(|a, b| b.1.total_cmp(&a.1));
    kws.truncate(KEYWORD_FEATURES);
    let sum: f64 = kws.iter().map(|(_, w)| w).sum();
    if sum > 0.0 {
        for (k, w) in kws {
            out.push((format!("{KEYWORD}{k}"), w / sum));
        }
    }
    out.push((format!("{SOURCE}{source_key}"), 1.0));
    // One source type covers many interests: it learns more slowly.
    out.push((format!("{KIND}{kind}"), KIND_WEIGHT));
    out
}

/// The family prefix of a feature name.
pub fn family(feature: &str) -> &str {
    feature.get(..2).unwrap_or("")
}

/// A feature name without its family prefix.
pub fn bare(feature: &str) -> &str {
    feature.get(2..).unwrap_or(feature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_prefer_title_words_and_drop_boilerplate() {
        let k = keywords(
            "Building a Dovetail Joint by Hand",
            "Click here to read more. A dovetail joint needs a saw, a chisel and patience. \
             Paul Sellers shows the chisel work. Subscribe to the newsletter.",
        );
        assert_eq!(k[0], "dovetail");
        assert!(k.contains(&"chisel".to_owned()));
        assert!(k.contains(&"paul seller".to_owned()), "{k:?}");
        assert!(
            !k.iter()
                .any(|w| w == "subscribe" || w == "click" || w == "newsletter")
        );
        assert!(k.len() <= KEYWORDS_PER_POST);
    }

    #[test]
    fn features_are_normalised_per_family() {
        let docs = [
            vec!["dovetail".to_owned(), "chisel".to_owned()],
            vec!["chisel".to_owned(), "plane".to_owned()],
            vec!["rocket".to_owned()],
        ];
        let idf = Idf::from_docs(docs.iter().map(Vec::as_slice));
        let f = post_features(
            &["woodworking".into(), "diy".into()],
            "youtube",
            "paul-sellers",
            &docs[0],
            &idf,
        );
        let sum = |p: &str| -> f64 {
            f.iter()
                .filter(|(n, _)| n.starts_with(p))
                .map(|(_, w)| w)
                .sum()
        };
        assert!((sum(TOPIC) - 1.0).abs() < 1e-9);
        assert!((sum(KEYWORD) - 1.0).abs() < 1e-9);
        assert!(f.contains(&("s:paul-sellers".into(), 1.0)));
        assert!(f.contains(&("y:youtube".into(), KIND_WEIGHT)));
        let topic = |n: &str| f.iter().find(|(x, _)| x == n).unwrap().1;
        assert!(topic("t:woodworking") > topic("t:diy"));
        assert_eq!(family("k:chisel"), "k:");
        assert_eq!(bare("k:chisel"), "chisel");
    }
}
