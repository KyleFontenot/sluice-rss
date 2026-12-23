//! Lemmy: recognising input, parsing the API (fixtures captured live from
//! lemmy.ca, lemmy.ml and lemmy.world in December 2026), and Reddit being
//! set aside.

use sluice_channels::*;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn first(input: &str) -> ChannelConfig {
    recognize(input)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no candidate for {input:?}"))
        .spec
        .config
}

fn configs(input: &str) -> Vec<ChannelConfig> {
    recognize(input)
        .into_iter()
        .map(|c| c.spec.config)
        .collect()
}

fn community(instance: &str, name: &str) -> LemmyConfig {
    LemmyConfig {
        instance: instance.into(),
        target: LemmyTarget::Community { name: name.into() },
        sort: None,
        min_score: None,
        include_nsfw: false,
    }
}

fn user(instance: &str, name: &str) -> LemmyConfig {
    LemmyConfig {
        target: LemmyTarget::User { name: name.into() },
        ..community(instance, "x")
    }
}

fn lemmy(c: LemmyConfig) -> ChannelConfig {
    ChannelConfig::Lemmy(c)
}

#[test]
fn community_inputs() {
    let ww = lemmy(community("lemmy.ca", "woodworking"));
    for input in [
        "!woodworking@lemmy.ca",
        "!Woodworking@Lemmy.ca",
        "https://lemmy.ca/c/woodworking",
        "lemmy.ca/c/woodworking",
        "https://lemmy.world/c/woodworking@lemmy.ca",
        "https://lemmy.ca/feeds/c/woodworking.xml",
    ] {
        assert_eq!(configs(input), vec![ww.clone()], "{input}");
        assert_eq!(recognize(input)[0].confidence, Confidence::High, "{input}");
    }
    let c = &recognize("!woodworking@lemmy.ca")[0];
    assert_eq!(c.label, "Lemmy community !woodworking@lemmy.ca");
    assert_eq!(c.spec.title.as_deref(), Some("Woodworking on lemmy.ca"));

    // A feed's sort carries over.
    assert_eq!(
        first("https://lemmy.world/feeds/c/rust.xml?sort=TopWeek"),
        lemmy(LemmyConfig {
            sort: Some(LemmySort::TopWeek),
            ..community("lemmy.world", "rust")
        })
    );
    // On a server not known to be Lemmy, a community path is tried first,
    // then the address as a feed or page.
    let kinds: Vec<ChannelKind> = configs("https://lemmy.example.org/c/gardening")
        .iter()
        .map(ChannelConfig::kind)
        .collect();
    assert_eq!(
        kinds,
        vec![ChannelKind::Lemmy, ChannelKind::Rss, ChannelKind::Website]
    );
    // ... and a user path last but one.
    let kinds: Vec<ChannelKind> = configs("https://forum.example.org/u/alice")
        .iter()
        .map(ChannelConfig::kind)
        .collect();
    assert_eq!(
        kinds,
        vec![ChannelKind::Rss, ChannelKind::Lemmy, ChannelKind::Website]
    );
}

#[test]
fn bare_community_names_are_guesses() {
    let c = recognize("!woodworking");
    assert_eq!(
        c.iter().map(|c| c.spec.config.clone()).collect::<Vec<_>>(),
        vec![
            lemmy(community("lemmy.world", "woodworking")),
            lemmy(community("lemmy.ml", "woodworking")),
            lemmy(community("sh.itjust.works", "woodworking")),
        ]
    );
    assert!(c.iter().all(|c| c.confidence == Confidence::Guess));
    assert!(is_name_query("!woodworking"));
    assert!(!is_name_query("!woodworking@lemmy.ca"));
}

#[test]
fn thresholds_and_sorts() {
    let with = |min: Option<i64>, sort: Option<LemmySort>| {
        lemmy(LemmyConfig {
            min_score: min,
            sort,
            ..community("lemmy.world", "woodworking")
        })
    };
    assert_eq!(first("!woodworking@lemmy.world 50"), with(Some(50), None));
    assert_eq!(
        first("!woodworking@lemmy.world 20+ points"),
        with(Some(20), None)
    );
    assert_eq!(
        first("!woodworking@lemmy.world top"),
        with(None, Some(LemmySort::TopWeek))
    );
    assert_eq!(
        first("!woodworking@lemmy.world top day 50"),
        with(Some(50), Some(LemmySort::TopDay))
    );
    assert_eq!(
        first("!woodworking@lemmy.world active"),
        with(None, Some(LemmySort::Active))
    );
    assert_eq!(
        first("https://lemmy.world/c/woodworking new"),
        with(None, Some(LemmySort::New))
    );
    // The auto title follows the threshold.
    let c = &recognize("!woodworking@lemmy.world 50")[0];
    assert_eq!(
        c.spec.title.as_deref(),
        Some("Woodworking on lemmy.world (50+ points)")
    );
    assert_eq!(
        auto_title(&c.spec.config).as_deref(),
        Some("Woodworking on lemmy.world (50+ points)")
    );
    assert!(is_auto_title(
        &c.spec.config,
        "Woodworking on lemmy.world (20+ points)"
    ));
    assert!(is_auto_title(&c.spec.config, "Woodworking on lemmy.world"));
    // Without a sort, a threshold polls the day's top.
    let ChannelConfig::Lemmy(l) = &c.spec.config else {
        panic!()
    };
    assert_eq!(l.effective_sort(), LemmySort::TopDay);
    assert_eq!(
        community("x.y", "z").effective_sort(),
        LemmySort::Hot,
        "default"
    );
}

#[test]
fn user_inputs() {
    let d = lemmy(user("lemmy.ml", "dessalines"));
    for input in [
        "@dessalines@lemmy.ml",
        "dessalines@lemmy.ml",
        "https://lemmy.ml/u/dessalines",
        "https://lemmy.ml/feeds/u/dessalines.xml",
    ] {
        assert_eq!(first(input), d, "{input}");
    }
    assert_eq!(configs("@dessalines@lemmy.ml"), vec![d.clone()]);
    // Unknown servers stay Mastodon at recognition (resolving probes Lemmy).
    assert_eq!(
        first("@alice@social.example.net").kind(),
        ChannelKind::Mastodon
    );
}

#[test]
fn identity_and_lookup_keys() {
    let spec = recognize("!woodworking@lemmy.ca 50")[0].spec.clone();
    let canon = canonical(&spec);
    assert_eq!(
        canon.fetch_url.as_deref(),
        Some("https://lemmy.ca/api/v3/post/list?community_name=woodworking&sort=TopDay&limit=50")
    );
    assert_eq!(
        canon.site_url.as_deref(),
        Some("https://lemmy.ca/c/woodworking")
    );
    let keys = |c: &ChannelConfig| lookup_keys(c);
    let meets = |a: &[String], b: &[String]| a.iter().any(|k| b.contains(k));
    // Read through another instance, or with the default sort spelled out:
    // the same community.
    let via_world = lemmy(community("lemmy.world", "Woodworking@lemmy.ca"));
    let explicit_hot = lemmy(LemmyConfig {
        sort: Some(LemmySort::Hot),
        ..community("lemmy.ca", "woodworking")
    });
    let plain = lemmy(community("lemmy.ca", "woodworking"));
    assert!(meets(&keys(&via_world), &keys(&plain)));
    assert!(meets(&keys(&explicit_hot), &keys(&plain)));
    assert!(!meets(&keys(&spec.config), &keys(&plain)));
    // Round trip through the DB columns; defaults stay out of the JSON.
    let json = plain.config_json();
    assert_eq!(
        json,
        serde_json::json!({"instance": "lemmy.ca", "target": {"type": "community", "name": "woodworking"}})
    );
    assert_eq!(
        ChannelConfig::from_parts(ChannelKind::Lemmy, json).unwrap(),
        plain
    );
    assert_eq!("lemmy".parse::<ChannelKind>().unwrap(), ChannelKind::Lemmy);
    assert_eq!(
        brand("lemmy", "https://lemmy.ca/c/woodworking#x", None),
        "lemmy"
    );
    assert!(!is_social("lemmy", "https://lemmy.ca/c/woodworking#x"));
}

#[test]
fn post_list() {
    let posts = parse::lemmy_posts(
        &fixture("lemmy_posts.json"),
        "lemmy.ca",
        parse::LemmyFilter::default(),
    )
    .unwrap();
    assert_eq!(posts.len(), 6);

    // An image post: the entry is the Lemmy post, the image shown.
    let lumber = &posts[0];
    assert_eq!(lumber.guid, "https://lemmy.world/post/56026963");
    assert_eq!(lumber.url, "https://lemmy.ca/post/75727908");
    assert_eq!(
        lumber.comments_url.as_deref(),
        Some("https://lemmy.ca/post/75727908")
    );
    assert!(
        lumber
            .title
            .as_deref()
            .unwrap()
            .starts_with("Went to a sawmill")
    );
    assert_eq!(lumber.engagement, Some(171.0));
    assert_eq!(lumber.comments, Some(9));
    assert_eq!(lumber.comments, Some(9));
    assert!((lumber.score.unwrap() - score::normalize(171.0)).abs() < 1e-9);
    assert_eq!(
        lumber.image.as_deref(),
        Some("https://lemmy.world/pictrs/image/85f6fd2e-4010-4268-abbf-2dfa8e4889e5.jpeg")
    );
    assert_eq!(lumber.author.as_deref(), Some("thenewred"));
    assert_eq!(
        lumber.author_handle.as_deref(),
        Some("@thenewred@lemmy.world")
    );
    let html = lumber.content_html.as_deref().unwrap();
    assert!(html.contains("<p>Quarter sawn white oak</p>"), "{html}");
    assert!(html.contains(r#"alt="8/4 walnut boards""#), "{html}");
    assert!(
        html.ends_with(
            r#"<p><a href="https://lemmy.ca/post/75727908">171 points, 9 comments</a></p>"#
        ),
        "{html}"
    );
    assert_eq!(lumber.published.unwrap().timestamp(), 1797902315);

    // A link post: the entry links to the article.
    let video = posts
        .iter()
        .find(|p| p.url.starts_with("https://www.youtube.com/"))
        .unwrap();
    assert_eq!(video.url, "https://www.youtube.com/watch?v=lK618YPbVSw");
    assert!(
        video
            .comments_url
            .as_deref()
            .unwrap()
            .starts_with("https://lemmy.ca/post/")
    );
    assert!(video.image.is_some(), "thumbnail");

    // A threshold, and NSFW posts.
    let strong = parse::lemmy_posts(
        &fixture("lemmy_posts.json"),
        "lemmy.ca",
        parse::LemmyFilter {
            min_score: Some(200),
            include_nsfw: false,
        },
    )
    .unwrap();
    let scores: Vec<f64> = strong.iter().map(|p| p.engagement.unwrap()).collect();
    assert_eq!(scores, vec![306.0, 223.0, 321.0]);

    let mut doc: serde_json::Value = serde_json::from_slice(&fixture("lemmy_posts.json")).unwrap();
    doc["posts"][0]["post"]["nsfw"] = true.into();
    doc["posts"][1]["community"]["nsfw"] = true.into();
    let bytes = serde_json::to_vec(&doc).unwrap();
    let safe = parse::lemmy_posts(&bytes, "lemmy.ca", parse::LemmyFilter::default()).unwrap();
    assert_eq!(safe.len(), 4);
    let all = parse::lemmy_posts(
        &bytes,
        "lemmy.ca",
        parse::LemmyFilter {
            min_score: None,
            include_nsfw: true,
        },
    )
    .unwrap();
    assert_eq!(all.len(), 6);
    // Pinned posts are moderator notices.
    doc["posts"][2]["post"]["featured_community"] = true.into();
    let bytes = serde_json::to_vec(&doc).unwrap();
    assert_eq!(
        parse::lemmy_posts(&bytes, "lemmy.ca", parse::LemmyFilter::default())
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn user_posts() {
    let posts = parse::lemmy_posts(
        &fixture("lemmy_user.json"),
        "lemmy.ml",
        parse::LemmyFilter::default(),
    )
    .unwrap();
    assert_eq!(posts.len(), 4);
    for p in &posts {
        assert_eq!(p.author.as_deref(), Some("Dessalines"));
        assert_eq!(p.author_handle.as_deref(), Some("@dessalines@lemmy.ml"));
        assert!(
            p.author_avatar
                .as_deref()
                .unwrap()
                .starts_with("https://lemmy.ml/pictrs/")
        );
    }
    // A magnet link isn't a web address: the entry is the Lemmy post.
    let magnet = posts
        .iter()
        .find(|p| p.title.as_deref().unwrap().starts_with("Lenin"))
        .unwrap();
    assert!(
        magnet.url.starts_with("https://lemmy.ml/post/"),
        "{}",
        magnet.url
    );
    let html = magnet.content_html.as_deref().unwrap();
    assert!(html.contains(">Magnet link</a>"), "{html}");
    assert!(!html.contains(">magnet:"), "{html}");
    // A text post links to itself.
    let text = posts
        .iter()
        .find(|p| p.title.as_deref().unwrap().starts_with("Does anyone"))
        .unwrap();
    assert_eq!(Some(text.url.as_str()), text.comments_url.as_deref());
}

#[test]
fn community_search() {
    let results = parse::lemmy_communities(&fixture("lemmy_search.json"), "lemmy.world");
    assert!(results.len() >= 3);
    let ww = &results[0];
    assert_eq!(ww.source, "lemmy");
    assert_eq!(ww.followers, Some(9522));
    // Found through lemmy.world, followed on its home instance.
    assert_eq!(
        ww.candidate.spec.config,
        lemmy(community("lemmy.ca", "woodworking"))
    );
    assert_eq!(ww.title, "Woodworking (!woodworking@lemmy.ca)");
    assert_eq!(
        ww.candidate.spec.title.as_deref(),
        Some("Woodworking on lemmy.ca")
    );
    assert!(
        ww.description
            .as_deref()
            .unwrap()
            .starts_with("A handmade home")
    );
    assert!(!ww.description.as_deref().unwrap().contains("]("));
    assert_eq!(
        ww.icon_url.as_deref().map(|u| u.starts_with("https://")),
        Some(true)
    );
    let ranked = parse::rank_search_results("woodworking", results);
    assert_eq!(ranked[0].followers, Some(9522));
    // The offline guess comes last.
    assert_eq!(ranked.last().unwrap().source, "guess");
}

#[test]
fn reddit_is_set_aside() {
    assert_eq!(
        ChannelKind::Reddit.unsupported(),
        Some(REDDIT_UNSUPPORTED_MESSAGE)
    );
    assert_eq!(ChannelKind::Lemmy.unsupported(), None);
    let target = RedditTarget::Subreddit {
        name: "Woodworking".into(),
    };
    assert_eq!(
        reddit_unsupported_notice(&target, None),
        "Reddit closed its feeds and public API in late 2026, so Sluice can't follow subreddits. Try Lemmy: !woodworking@lemmy.world"
    );
    assert!(
        reddit_unsupported_notice(&target, Some("!woodworking@lemmy.ca"))
            .ends_with("Try Lemmy: !woodworking@lemmy.ca")
    );
}

#[tokio::test]
async fn reddit_never_resolves() {
    // No network: Reddit is refused before anything is fetched, and input
    // naming Reddit doesn't fall through to the Lemmy guess.
    let http = default_client();
    for input in ["r/woodworking", "https://www.reddit.com/r/rust/", "u/spez"] {
        let err = resolve_input(input, &http).await.unwrap_err();
        assert!(
            matches!(err, ChannelError::Unsupported(_)),
            "{input}: {err}"
        );
        assert!(err.to_string().starts_with("Reddit closed its feeds"));
    }
}
