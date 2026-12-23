//! Story clustering and importance on real headlines (fixture taken from the
//! default outlets on 2026-12-22): four events covered by 3 to 8 outlets,
//! plus unrelated stories, one of them about measles in Switzerland.

use std::collections::{BTreeSet, HashMap};

use sluice_channels::worldnews::cluster::{self, Article, Clusterer};

#[derive(serde::Deserialize)]
struct Fixture {
    #[serde(flatten)]
    article: Article,
    event: String,
}

fn fixture() -> Vec<(Article, String)> {
    let text = include_str!("fixtures/worldnews_articles.json");
    serde_json::from_str::<Vec<Fixture>>(text)
        .unwrap()
        .into_iter()
        .map(|f| (f.article, f.event))
        .collect()
}

/// Other articles of the same two days: only the token weights see them
/// (in a live channel the window holds a few hundred articles).
fn background() -> Vec<Article> {
    serde_json::from_str(include_str!("fixtures/worldnews_background.json")).unwrap()
}

/// A clusterer weighing tokens over the fixture and the background.
fn clusterer(existing: Vec<(Option<i64>, Vec<Article>)>, incoming: &[Article]) -> Clusterer {
    let mut corpus = background();
    corpus.extend(incoming.iter().cloned());
    Clusterer::new(existing, &corpus)
}

/// Events per story, as sets of fixture labels.
fn stories(c: &Clusterer, events: &HashMap<String, String>) -> Vec<BTreeSet<String>> {
    c.clusters
        .iter()
        .filter(|s| !s.members.is_empty())
        .map(|s| s.members.iter().map(|m| events[&m.key].clone()).collect())
        .collect()
}

fn check(c: &Clusterer, fx: &[(Article, String)]) {
    let events: HashMap<String, String> =
        fx.iter().map(|(a, e)| (a.key.clone(), e.clone())).collect();
    let got = stories(c, &events);
    // No false merges: every story is about one event.
    for s in &got {
        assert_eq!(s.len(), 1, "a story mixes events: {s:?}");
    }
    // No false splits: every event is one story.
    let mut per_event: HashMap<String, usize> = HashMap::new();
    for s in &got {
        *per_event
            .entry(s.iter().next().unwrap().clone())
            .or_default() += 1;
    }
    for (event, n) in per_event {
        assert_eq!(n, 1, "{event} is split into {n} stories");
    }
}

#[test]
fn clusters_events_without_false_merges_or_splits() {
    let fx = fixture();
    let articles: Vec<Article> = fx.iter().map(|(a, _)| a.clone()).collect();
    let mut c = clusterer(Vec::new(), &articles);
    c.run(articles);
    c.merge_similar();
    check(&c, &fx);
    assert_eq!(
        c.clusters.iter().filter(|s| !s.members.is_empty()).count(),
        4 + 9
    );
}

#[test]
fn incremental_assignment_matches_a_single_run() {
    // Half the articles are stored stories already; the rest arrive later.
    let fx = fixture();
    let mut sorted: Vec<Article> = fx.iter().map(|(a, _)| a.clone()).collect();
    sorted.sort_by_key(|a| a.published);
    let (first, later) = sorted.split_at(sorted.len() / 2);
    let mut c = clusterer(Vec::new(), first);
    c.run(first.to_vec());
    c.merge_similar();
    let existing: Vec<(Option<i64>, Vec<Article>)> = c
        .clusters
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.members.is_empty())
        .map(|(i, s)| (Some(i as i64), s.members.clone()))
        .collect();
    let stored = existing.len();
    let mut c = clusterer(existing, later);
    let assigned = c.run(later.to_vec());
    c.merge_similar();
    check(&c, &fx);
    // Late Red Cross coverage joined the stored story instead of starting one.
    let red_cross_late = later
        .iter()
        .zip(&assigned)
        .filter(|(a, _)| a.title.contains("Red Cross"))
        .map(|(_, i)| *i)
        .collect::<Vec<_>>();
    assert!(!red_cross_late.is_empty());
    assert!(red_cross_late.iter().all(|i| *i < stored));
}

#[test]
fn importance_ranks_breadth_then_home_region() {
    let fx = fixture();
    let articles: Vec<Article> = fx.iter().map(|(a, _)| a.clone()).collect();
    let now = articles.iter().map(|a| a.published).max().unwrap();
    let mut c = clusterer(Vec::new(), &articles);
    c.run(articles);
    c.merge_similar();
    let mut ranked: Vec<(f64, String, usize)> = c
        .clusters
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.members.is_empty())
        .map(|(i, s)| {
            let st = cluster::stats(&s.members, "us");
            let lead = &s.members[c.lead(i)].title;
            (cluster::importance(&st, now), lead.clone(), st.outlets)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    assert!(ranked[0].1.contains("Red Cross"), "{ranked:?}");
    assert!(ranked[1].1.contains("Maradona"), "{ranked:?}");
    // The four multi-outlet events lead; singletons trail.
    assert!(ranked[..4].iter().all(|r| r.2 >= 3), "{ranked:?}");
    assert!(ranked[4..].iter().all(|r| r.2 == 1), "{ranked:?}");

    // Home region: the same coverage counts more from US feeds.
    let mk = |region: &str| {
        let members: Vec<Article> = (0..3)
            .map(|i| Article {
                key: format!("k{i}"),
                outlet: format!("o{i}"),
                region: region.into(),
                title: "t".into(),
                text: String::new(),
                url: format!("https://e/{i}"),
                published: now,
                links: vec![],
            })
            .collect();
        cluster::importance(&cluster::stats(&members, "us"), now)
    };
    assert!(mk("us") > mk("world"));
    assert!(mk("politics") > mk("world"));
}

#[test]
fn lead_headline_avoids_live_pages_and_questions() {
    let fx = fixture();
    let articles: Vec<Article> = fx
        .iter()
        .filter(|(_, e)| e == "maradona")
        .map(|(a, _)| a.clone())
        .collect();
    let mut c = clusterer(Vec::new(), &articles);
    c.run(articles);
    let lead = &c.clusters[0].members[c.lead(0)].title;
    assert!(!lead.starts_with('🔴'), "{lead}");
    assert!(lead.contains("Maradona"));
}

#[test]
#[ignore]
fn debug_parts() {
    // Prints the parts of every same-event pair and the 15 most similar
    // pairs of different events (fixture and background).
    let fx = fixture();
    let articles: Vec<Article> = fx.iter().map(|(a, _)| a.clone()).collect();
    let c = clusterer(Vec::new(), &articles);
    let mut all: Vec<(Article, String)> = fx.clone();
    all.extend(background().into_iter().map(|a| {
        let k = a.key.clone();
        (a, format!("bg:{k}"))
    }));
    let mut same = Vec::new();
    let mut diff = Vec::new();
    for (i, (a, ea)) in all.iter().enumerate() {
        for (b, eb) in &all[i + 1..] {
            if ea.starts_with("bg:") && eb.starts_with("bg:") {
                continue;
            }
            let p = c.parts(a, b);
            let s = c.similarity(a, b);
            let line = format!(
                "{s:.2} t{:.2} b{:.2} e{:.2} v{:.2} | {} | {}",
                p.title,
                p.body,
                p.entity,
                p.evidence,
                a.title.chars().take(45).collect::<String>(),
                b.title.chars().take(45).collect::<String>()
            );
            if ea == eb {
                same.push((s, line))
            } else {
                diff.push((s, line))
            }
        }
    }
    same.sort_by(|a, b| a.0.total_cmp(&b.0));
    diff.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("SAME (weakest first)");
    for l in &same {
        println!("{}", l.1);
    }
    println!("DIFF (strongest first)");
    for l in diff.iter().take(25) {
        println!("{}", l.1);
    }
}
