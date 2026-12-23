//! Content channels: keyword watches, Wikipedia, APOD, podcasts,
//! Bluesky custom feeds and lists, Letterboxd. Fixtures are real responses
//! captured 2026-12-22/23 (trimmed to a few items).

use sluice_channels::*;
use url::Url;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn first(input: &str) -> Candidate {
    recognize(input)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("nothing recognised in {input:?}"))
}

// ---- recognition ------------------------------------------------------------

#[test]
fn recognises_content_inputs() {
    assert_eq!(first("apod").spec.kind(), ChannelKind::Apod);
    assert_eq!(
        first("https://apod.nasa.gov/apod/astropix.html")
            .spec
            .kind(),
        ChannelKind::Apod
    );
    assert_eq!(
        first("https://science.nasa.gov/apod/").spec.kind(),
        ChannelKind::Apod
    );

    let ChannelConfig::Wikipedia(w) = first("on this day").spec.config else {
        panic!()
    };
    assert_eq!(w.lang, "en");
    assert_eq!(
        w.target,
        WikipediaTarget::Daily {
            sections: vec![WikiSection::Onthisday]
        }
    );
    let ChannelConfig::Wikipedia(w) = first("wikipedia:de").spec.config else {
        panic!()
    };
    assert_eq!(w.lang, "de");

    let ChannelConfig::Wikipedia(w) =
        first("https://en.wikipedia.org/wiki/Rust_(programming_language)")
            .spec
            .config
    else {
        panic!()
    };
    assert_eq!(
        w.target,
        WikipediaTarget::Article {
            title: "Rust_(programming_language)".into(),
            min_bytes: None
        }
    );
    let ChannelConfig::Wikipedia(w) = first("https://fr.m.wikipedia.org/wiki/Caf%C3%A9")
        .spec
        .config
    else {
        panic!()
    };
    assert_eq!(
        (w.lang.as_str(), &w.target),
        (
            "fr",
            &WikipediaTarget::Article {
                title: "Café".into(),
                min_bytes: None
            }
        )
    );
    assert!(
        recognize("https://en.wikipedia.org/wiki/Special:Random").is_empty()
            || first("https://en.wikipedia.org/wiki/Special:Random")
                .spec
                .kind()
                != ChannelKind::Wikipedia
    );

    let ChannelConfig::Keyword(k) = first("watch: \"solar power\"").spec.config else {
        panic!()
    };
    assert_eq!(k.query, "\"solar power\"");
    assert_eq!(
        k.sources,
        vec![KeywordSource::News, KeywordSource::Hackernews]
    );

    let ChannelConfig::Letterboxd(l) = first("https://letterboxd.com/dave/films/diary/")
        .spec
        .config
    else {
        panic!()
    };
    assert_eq!(l.username, "dave");
    assert_eq!(
        first("letterboxd:Dave").spec.kind(),
        ChannelKind::Letterboxd
    );
    // The site's own pages aren't members.
    assert!(
        recognize("https://letterboxd.com/film/dune-part-two/")
            .iter()
            .all(|c| c.spec.kind() != ChannelKind::Letterboxd)
    );

    let ChannelConfig::Podcast(p) =
        first("https://podcasts.apple.com/us/podcast/the-daily/id1200361736")
            .spec
            .config
    else {
        panic!()
    };
    assert_eq!(p.apple_id.as_deref(), Some("1200361736"));
    let ChannelConfig::Podcast(p) =
        first("https://open.spotify.com/show/2mTUnDkuKUkhiueKcVWoP0?si=abc")
            .spec
            .config
    else {
        panic!()
    };
    assert_eq!(p.spotify_id.as_deref(), Some("2mTUnDkuKUkhiueKcVWoP0"));

    let c = first("https://www.goodreads.com/user/show/1234-someone");
    assert_eq!(c.spec.kind(), ChannelKind::Goodreads);
    assert!(c.spec.kind().unsupported().is_some());
}

#[test]
fn recognises_bluesky_feeds_and_lists() {
    let ChannelConfig::Bluesky(b) = first("https://bsky.app/profile/bsky.app/feed/whats-hot")
        .spec
        .config
    else {
        panic!()
    };
    assert_eq!(
        b.target,
        BlueskyTarget::Feed {
            uri: "at://bsky.app/app.bsky.feed.generator/whats-hot".into(),
            name: None
        }
    );
    let ChannelConfig::Bluesky(b) =
        first("https://bsky.app/profile/did:plc:z72i7hdynmk6r22z27h6tvur/lists/3lvpca43j5z26")
            .spec
            .config
    else {
        panic!()
    };
    assert_eq!(
        b.target,
        BlueskyTarget::List {
            uri: "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.graph.list/3lvpca43j5z26".into(),
            name: None
        }
    );
    // A profile is still an account.
    assert!(matches!(
        first("https://bsky.app/profile/bsky.app").spec.config,
        ChannelConfig::Bluesky(BlueskyConfig {
            target: BlueskyTarget::Account { .. },
            ..
        })
    ));
}

#[test]
fn same_channel_keys() {
    let by_feed = ChannelConfig::Podcast(podcast::PodcastConfig {
        url: "https://feeds.simplecast.com/Sl5CSM3S".into(),
        apple_id: Some("1200361736".into()),
        spotify_id: None,
    });
    let by_apple = first("https://podcasts.apple.com/us/podcast/the-daily/id1200361736")
        .spec
        .config;
    let a = lookup_keys(&by_feed);
    assert!(lookup_keys(&by_apple).iter().any(|k| a.contains(k)));

    let mut k1 = KeywordConfig::new("SQLite");
    k1.sources = vec![KeywordSource::Hackernews, KeywordSource::News];
    let k2 = KeywordConfig::new("sqlite");
    assert_eq!(
        lookup_keys(&ChannelConfig::Keyword(k1)),
        lookup_keys(&ChannelConfig::Keyword(k2))
    );
}

// ---- keyword watches --------------------------------------------------------

fn kw(sources: &[KeywordSource]) -> KeywordConfig {
    let mut c = KeywordConfig::new("sqlite");
    c.sources = sources.to_vec();
    c
}

#[test]
fn keyword_sources_parse() {
    let c = kw(&KeywordSource::ALL);
    let hn = parse::keyword_source(
        KeywordSource::Hackernews,
        &c,
        &fixture("keyword_hn.json"),
        "https://hn.algolia.com/api/v1/search_by_date",
    )
    .unwrap();
    assert!(!hn.is_empty());
    assert!(
        hn.iter()
            .all(|p| p.extra.as_ref().unwrap()["sources"][0] == "hackernews")
    );
    assert!(
        hn[0]
            .comments_url
            .as_deref()
            .unwrap()
            .starts_with("https://news.ycombinator.com/item?id=")
    );

    let se = parse::keyword_source(
        KeywordSource::Stackexchange,
        &c,
        &fixture("keyword_stackexchange.json"),
        "https://api.stackexchange.com/2.3/search/advanced",
    )
    .unwrap();
    assert!(!se.is_empty());
    let q = &se[0];
    assert!(
        q.url.starts_with("https://stackoverflow.com/questions/"),
        "{}",
        q.url
    );
    assert!(
        q.title
            .as_deref()
            .is_some_and(|t| !t.contains("&#39;") && !t.contains("&quot;"))
    );
    assert!(q.content_html.as_deref().unwrap().contains("Tags: "));

    let lemmy = parse::keyword_source(
        KeywordSource::Lemmy,
        &c,
        &fixture("keyword_lemmy.json"),
        "https://lemmy.world/api/v3/search",
    )
    .unwrap();
    assert!(!lemmy.is_empty());

    let bsky = parse::keyword_source(
        KeywordSource::Bluesky,
        &c,
        &fixture("keyword_bluesky.json"),
        "https://api.bsky.app/xrpc/app.bsky.feed.searchPosts",
    )
    .unwrap();
    assert!(!bsky.is_empty());
    // Social posts get the start of their text as a headline.
    assert!(bsky.iter().all(|p| {
        p.title
            .as_deref()
            .is_some_and(|t| !t.is_empty() && t.chars().count() <= 111)
    }));

    let masto = parse::keyword_source(
        KeywordSource::Mastodon,
        &c,
        &fixture("mastodon_tag.json"),
        "https://mastodon.social/api/v1/timelines/tag/rust",
    )
    .unwrap();
    assert!(!masto.is_empty());

    let news = parse::keyword_source(
        KeywordSource::News,
        &c,
        &fixture("google_news_search.xml"),
        "https://news.google.com/rss/search?q=x",
    )
    .unwrap();
    assert_eq!(news.len(), 6);
    let n = &news[0];
    let outlet = n.author.as_deref().unwrap();
    assert!(
        !n.title
            .as_deref()
            .unwrap()
            .ends_with(&format!(" - {outlet}")),
        "{:?}",
        n.title
    );
    assert!(
        n.content_html
            .as_deref()
            .unwrap()
            .contains(&format!("Read at {outlet}"))
    );

    let bing = parse::keyword_source(
        KeywordSource::Bing,
        &c,
        &fixture("bing_news_search.xml"),
        "https://www.bing.com/news/search?q=x&format=rss",
    )
    .unwrap();
    assert_eq!(bing.len(), 6);
    assert!(
        bing[0].url.starts_with("https://www.msn.com/"),
        "{}",
        bing[0].url
    );
    assert_eq!(bing[0].author.as_deref(), Some("TechRadar on MSN"));
    assert!(
        bing[0]
            .image
            .as_deref()
            .unwrap()
            .starts_with("https://www.bing.com/th?id=")
    );

    let arxiv = parse::keyword_source(
        KeywordSource::Arxiv,
        &c,
        &fixture("arxiv_query.xml"),
        "https://export.arxiv.org/api/query",
    )
    .unwrap();
    assert_eq!(arxiv.len(), 3);
    assert!(arxiv[0].url.contains("arxiv.org/abs/"), "{}", arxiv[0].url);
    assert!(arxiv[0].content_html.as_deref().unwrap().contains("/pdf/"));
    assert!(!arxiv[0].title.as_deref().unwrap().contains('\n'));
}

#[test]
fn keyword_merge_dedupes_and_excludes() {
    let mut c = kw(&[KeywordSource::News, KeywordSource::Hackernews]);
    let hn = parse::keyword_source(
        KeywordSource::Hackernews,
        &c,
        &fixture("keyword_hn.json"),
        "https://hn.algolia.com/",
    )
    .unwrap();
    // The same story from "news", at an address with tracking parameters.
    let mut dupe = hn[0].clone();
    dupe.url = format!(
        "{}?utm_source=rss",
        hn[0].url.replacen("https://", "https://www.", 1)
    );
    dupe.engagement = None;
    dupe.comments = None;
    dupe.comments_url = None;
    dupe.extra =
        Some(serde_json::json!({"type": "keyword", "query": "sqlite", "sources": ["news"]}));
    let merged = parse::keyword_merge(&c, vec![vec![dupe], hn.clone()]);
    assert_eq!(merged.len(), hn.len());
    let story = merged.iter().find(|p| p.title == hn[0].title).unwrap();
    assert_eq!(
        story.extra.as_ref().unwrap()["sources"],
        serde_json::json!(["news", "hackernews"])
    );
    assert!(
        story.comments_url.is_some(),
        "Hacker News's discussion is kept"
    );
    assert!(story.guid.starts_with("kw:"));

    // Excluded words drop posts (whole words only).
    let word = hn[0]
        .title
        .as_deref()
        .unwrap()
        .split_whitespace()
        .find(|w| w.len() > 4)
        .unwrap()
        .to_lowercase();
    let word: String = word.chars().filter(|c| c.is_alphanumeric()).collect();
    c.exclude = vec![word.clone()];
    let merged = parse::keyword_merge(&c, vec![hn.clone()]);
    assert!(
        merged
            .iter()
            .all(|p| !p.title.as_deref().unwrap().to_lowercase().contains(&word))
    );
}

// ---- Wikipedia --------------------------------------------------------------

#[test]
fn wikipedia_daily_sections() {
    let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
    let all = [
        WikiSection::Onthisday,
        WikiSection::Featured,
        WikiSection::Picture,
        WikiSection::News,
        WikiSection::Dyk,
    ];
    let posts =
        parse::wikipedia_featured(&fixture("wikipedia_featured.json"), "en", date, &all).unwrap();
    assert_eq!(posts.len(), 5);
    let otd = &posts[0];
    assert_eq!(otd.guid, "wikipedia:en:onthisday:2026-12-23");
    assert_eq!(otd.title.as_deref(), Some("On this day: December 23"));
    let extra = otd.extra.as_ref().unwrap();
    assert_eq!(extra["type"], "wikipedia_onthisday");
    let events = extra["events"].as_array().unwrap();
    assert_eq!(events.len(), 5);
    // Newest year first.
    assert!(events[0]["year"].as_i64() >= events[1]["year"].as_i64());
    assert!(
        events[0]["pages"][0]["url"]
            .as_str()
            .unwrap()
            .starts_with("https://en.wikipedia.org/wiki/")
    );

    let tfa = &posts[1];
    assert_eq!(tfa.extra.as_ref().unwrap()["type"], "wikipedia_featured");
    assert!(tfa.url.starts_with("https://en.wikipedia.org/wiki/"));
    assert!(tfa.content_html.as_deref().unwrap().contains("<b>"));

    let pic = &posts[2];
    let e = pic.extra.as_ref().unwrap();
    assert_eq!(e["type"], "wikipedia_picture");
    assert!(e["image"].as_str().unwrap().starts_with("https://"));
    assert!(e["license"].is_string());
    assert!(
        pic.url
            .starts_with("https://commons.wikimedia.org/wiki/File:")
    );

    let news = &posts[3];
    let html = news.content_html.as_deref().unwrap();
    assert!(
        !html.contains("href=\"./"),
        "relative links are made absolute"
    );
    assert_eq!(
        news.extra.as_ref().unwrap()["stories"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(posts[4].extra.as_ref().unwrap()["type"], "wikipedia_dyk");

    // Only what was asked for.
    let only = parse::wikipedia_featured(
        &fixture("wikipedia_featured.json"),
        "en",
        date,
        &[WikiSection::Picture],
    )
    .unwrap();
    assert_eq!(only.len(), 1);
}

#[test]
fn wikipedia_revisions() {
    let page = parse::wikipedia_revisions(&fixture("wikipedia_revisions.json")).unwrap();
    assert_eq!(page.title, "SQLite");
    assert_eq!(page.revisions.len(), 20);
    let bots = parse::wikipedia_bots(&fixture("wikipedia_users.json"));
    assert_eq!(bots, vec!["ZackBot".to_owned()]);
    let found = parse::wikipedia_substantive(&page, &bots, 100);
    // The newest edit added 129 bytes and is by a person; the bot's is out.
    assert_eq!(found[0].0.revid, 1391506538);
    assert_eq!(found[0].1, 129);
    assert!(
        found
            .iter()
            .all(|(r, d)| !r.minor && d.abs() >= 100 && r.user.as_deref() != Some("ZackBot"))
    );

    let (added, removed) = parse::wikipedia_compare(&fixture("wikipedia_compare.json"));
    assert!(!added.is_empty());
    let post =
        parse::wikipedia_revision_post("en", &page.title, found[0].0, found[0].1, &added, &removed);
    assert_eq!(post.guid, "wikipedia:en:rev:1391506538");
    assert!(post.url.contains("diff=1391506538"));
    assert_eq!(post.author.as_deref(), Some("Anrm786"));
    let e = post.extra.as_ref().unwrap();
    assert_eq!(e["type"], "wikipedia_revision");
    assert_eq!(e["delta"], 129);
    let html = post.content_html.as_deref().unwrap();
    assert!(html.contains("<b>Added</b>"));
    assert!(
        !html.contains("{{"),
        "templates are dropped from the summary: {html}"
    );
}

// ---- APOD -------------------------------------------------------------------

#[test]
fn apod_feed() {
    let posts = parse::apod_feed(&fixture("apod_basic.xml")).unwrap();
    assert_eq!(posts.len(), 4);
    let video = &posts[0];
    assert_eq!(
        video.title.as_deref(),
        Some("Stars Dance and Sing with Gaia")
    );
    assert_eq!(video.guid, "apod:2026-12-22");
    let e = video.extra.as_ref().unwrap();
    assert_eq!(e["media_type"], "video");
    assert_eq!(e["video_id"], "_3pqiS2mtrI");
    assert_eq!(
        e["video_url"],
        "https://www.youtube.com/watch?v=_3pqiS2mtrI"
    );
    assert!(e["credit"].as_str().unwrap().starts_with("ESA/Gaia/DPAC"));
    assert_eq!(e["source"], "feed");
    let html = video.content_html.as_deref().unwrap();
    assert!(
        !html.contains("Explanation:") && !html.contains("Tomorrow"),
        "{html}"
    );

    let image = &posts[1];
    let e = image.extra.as_ref().unwrap();
    assert_eq!(e["media_type"], "image");
    assert!(
        e["image"].as_str().unwrap().contains("/dynamicimage/"),
        "{}",
        e["image"]
    );
    assert!(
        e["hd_image"]
            .as_str()
            .unwrap()
            .ends_with("NGC1365_Bayliss.jpg")
    );
    assert!(
        e["alt"]
            .as_str()
            .unwrap()
            .starts_with("A colorful spiral galaxy")
    );
    assert_eq!(image.image.as_deref(), e["image"].as_str());
}

#[test]
fn apod_api() {
    // api.nasa.gov's documented shape (the service was down when the
    // fixtures were captured; this is its answer for a range).
    let json = br#"[{"copyright":"\nJane Doe\n","date":"2026-12-20","explanation":"A galaxy.","hdurl":"https://apod.nasa.gov/apod/image/2612/x.jpg","media_type":"image","service_version":"v1","title":"A Galaxy","url":"https://apod.nasa.gov/apod/image/2612/x1024.jpg"},
        {"date":"2026-12-21","explanation":"A video.","media_type":"video","service_version":"v1","thumbnail_url":"https://img.youtube.com/vi/abcdefghijk/0.jpg","title":"A Video","url":"https://www.youtube.com/embed/abcdefghijk?rel=0"}]"#;
    let posts = parse::apod_api(json).unwrap();
    assert_eq!(posts[0].guid, "apod:2026-12-21");
    assert_eq!(posts[0].extra.as_ref().unwrap()["video_id"], "abcdefghijk");
    assert_eq!(posts[1].author.as_deref(), Some("Jane Doe"));
    assert_eq!(posts[1].url, "https://apod.nasa.gov/apod/ap261220.html");
}

// ---- podcasts -----------------------------------------------------------------

#[test]
fn podcast_episodes() {
    let base = Url::parse("https://mp3s.nashownotes.com/pc20rss.xml").unwrap();
    let (title, posts) = parse::podcast_feed(&fixture("podcast_pc20.xml"), &base).unwrap();
    assert_eq!(title.as_deref(), Some("Podcasting 2.0"));
    assert_eq!(posts.len(), 3);
    let e = posts[0].extra.as_ref().unwrap();
    assert_eq!(e["type"], "podcast");
    assert_eq!(e["duration"], 5494);
    assert!(
        e["chapters_url"]
            .as_str()
            .unwrap()
            .ends_with("Chapters.json")
    );
    assert!(e["audio_url"].as_str().unwrap().ends_with(".mp3"));
    assert!(e["image"].as_str().unwrap().starts_with("https://"));
}

#[test]
fn itunes_and_spotify() {
    let (feed, name, art) = parse::itunes_feed(&fixture("itunes_lookup.json"), None).unwrap();
    assert_eq!(feed, "https://feeds.simplecast.com/Sl5CSM3S");
    assert_eq!(name, "The Daily");
    assert!(art.is_some());
    assert!(parse::itunes_feed(&fixture("itunes_lookup.json"), Some("Up First")).is_none());

    let html = String::from_utf8(fixture("spotify_show.html")).unwrap();
    let (show, publisher) = parse::spotify_show(&html).unwrap();
    assert_eq!(show, "Up First from NPR");
    assert_eq!(publisher.as_deref(), Some("NPR"));
}

#[test]
fn search_finds_podcasts() {
    let results = parse::itunes_podcasts(&fixture("itunes_search.json"));
    assert!(!results.is_empty());
    assert!(
        results
            .iter()
            .all(|r| r.candidate.spec.kind() == ChannelKind::Podcast)
    );
}

// ---- Bluesky feeds and lists ----------------------------------------------------

#[test]
fn bluesky_custom_feeds() {
    let info = parse::bluesky_feed_info(&fixture("bluesky_feed_generator.json")).unwrap();
    let (name, avatar, creator) = (info.name, info.avatar, info.creator);
    assert_eq!(name, "Discover");
    assert!(avatar.is_some());
    assert_eq!(creator.as_deref(), Some("@bsky.app"));
    let name = parse::bluesky_feed_info(&fixture("bluesky_list.json"))
        .unwrap()
        .name;
    assert_eq!(name, "Community Showcase");

    for f in ["bluesky_custom_feed.json", "bluesky_list_feed.json"] {
        let posts = parse::bluesky_posts(&fixture(f), None).unwrap();
        assert!(!posts.is_empty(), "{f}");
        assert!(
            posts.iter().all(
                |p| p.author_handle.is_some() && p.url.starts_with("https://bsky.app/profile/")
            )
        );
    }
}

// ---- Letterboxd -------------------------------------------------------------

#[test]
fn letterboxd_diary_and_reviews() {
    let base = Url::parse("https://letterboxd.com/dave/rss/").unwrap();
    let (title, posts) = parse::letterboxd_feed(&fixture("letterboxd_rss.xml"), &base).unwrap();
    assert_eq!(title.as_deref(), Some("Letterboxd - Dave Vis"));
    assert_eq!(posts.len(), 8);
    let p = &posts[0];
    assert_eq!(p.title.as_deref(), Some("Deadpool & Wolverine (2024)"));
    let e = p.extra.as_ref().unwrap();
    assert_eq!(e["service"], "letterboxd");
    assert_eq!(e["rating"], 3.5);
    assert_eq!(e["liked"], true);
    assert_eq!(e["rewatch"], false);
    assert_eq!(e["watched"], "2026-12-19");
    assert_eq!(e["has_review"], false);
    assert!(
        e["poster"]
            .as_str()
            .unwrap()
            .starts_with("https://a.ltrbxd.com/")
    );
    assert!(
        p.content_html
            .as_deref()
            .unwrap()
            .starts_with("<p><b>★★★½</b> ♥</p>")
    );
    assert!(
        !p.content_html.as_deref().unwrap().contains("<img"),
        "the poster is the image, not in the text"
    );

    let (_, reviews) =
        parse::letterboxd_feed(&fixture("letterboxd_reviews_rss.xml"), &base).unwrap();
    let r = &reviews[0];
    assert_eq!(r.extra.as_ref().unwrap()["has_review"], true);
    assert!(
        r.content_html
            .as_deref()
            .unwrap()
            .contains("Really liked the visual style")
    );
}
