use sluice_channels::website::{ArticleLink, article_links, new_posts};
use url::Url;

fn links(fixture: &str, page: &str) -> Vec<(String, String)> {
    let html = std::fs::read_to_string(format!(
        "{}/tests/fixtures/{fixture}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    article_links(&html, &Url::parse(page).unwrap())
        .into_iter()
        .map(|l| (l.url, l.title))
        .collect()
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

#[test]
fn wordpress_blog() {
    assert_eq!(
        links("wordpress_blog.html", "https://sawdust.example/"),
        pairs(&[
            (
                "https://sawdust.example/2026/12/hand-cut-dovetails-for-beginners/",
                "Hand-cut dovetails for beginners"
            ),
            (
                "https://sawdust.example/2026/11/oil-vs-wax-finishes/",
                "Oil vs. wax finishes"
            ),
            (
                "https://sawdust.example/2026/11/sharpening-chisels/",
                "Sharpening chisels"
            ),
        ])
    );
}

#[test]
fn ghost_newsletter() {
    assert_eq!(
        links("ghost_newsletter.html", "https://margin.example/"),
        pairs(&[
            (
                "https://margin.example/why-the-printing-press-was-slow/",
                "Why the printing press was slow to change anything"
            ),
            ("https://margin.example/marginalia/", "Marginalia"),
            (
                "https://margin.example/reading-in-public/",
                "Reading in public"
            ),
        ])
    );
}

#[test]
fn hand_made_personal_site() {
    assert_eq!(
        links("personal_site.html", "https://jo.example.org/"),
        pairs(&[
            (
                "https://jo.example.org/writing/fixing-my-old-thinkpad.html",
                "fixing my old thinkpad"
            ),
            (
                "https://jo.example.org/writing/notes-on-sourdough.html",
                "notes on sourdough"
            ),
            (
                "https://jo.example.org/writing/why-i-still-use-irc.html",
                "why i still use irc"
            ),
            ("https://jo.example.org/writing/moving.html", "moving"),
        ])
    );
}

#[test]
fn news_listing() {
    assert_eq!(
        links("news_listing.html", "https://www.gazette.example/news"),
        pairs(&[
            (
                "https://www.gazette.example/news/2026-12-21-bridge-reopens-after-repairs",
                "Bridge reopens after three months of repairs"
            ),
            (
                "https://www.gazette.example/news/2026-12-20-council-approves-budget",
                "Council approves next year's budget"
            ),
            (
                "https://www.gazette.example/sports/2026-12-20-river-hawks-win-again",
                "River Hawks win again"
            ),
        ])
    );
}

#[test]
fn only_unseen_links_become_posts() {
    let page = [
        ArticleLink {
            url: "https://x.example/c".into(),
            title: "C".into(),
        },
        ArticleLink {
            url: "https://x.example/b".into(),
            title: "B".into(),
        },
        ArticleLink {
            url: "https://x.example/a".into(),
            title: "A".into(),
        },
    ];
    let (first, seen) = new_posts(&page[1..], &[]);
    assert_eq!(first.len(), 2);
    assert_eq!(seen, vec!["https://x.example/b", "https://x.example/a"]);
    let (second, seen) = new_posts(&page, &seen);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].url, "https://x.example/c");
    assert_eq!(second[0].title.as_deref(), Some("C"));
    assert!(second[0].published.is_some());
    assert_eq!(seen[0], "https://x.example/c");
    let (third, _) = new_posts(&page, &seen);
    assert!(third.is_empty());
    // Page order is kept as a recency proxy.
    assert!(first[0].published > first[1].published);
}
