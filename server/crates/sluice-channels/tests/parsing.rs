use sluice_channels::{Candidate, ChannelConfig, MastodonTarget, parse, score};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[test]
fn reddit_listing() {
    let posts = parse::reddit_listing(&fixture("reddit_listing.json"), None).unwrap();
    // The stickied thread and the comment (t1) are skipped.
    assert_eq!(posts.len(), 3);
    let desk = &posts[0];
    assert_eq!(desk.guid, "t3_1hk7f2x");
    assert_eq!(
        desk.title.as_deref(),
        Some("Finished my first live-edge walnut desk")
    );
    assert_eq!(desk.url, "https://i.redd.it/abc123xyz.jpeg");
    assert_eq!(
        desk.comments_url.as_deref(),
        Some(
            "https://www.reddit.com/r/woodworking/comments/1hk7f2x/finished_my_first_liveedge_walnut_desk/"
        )
    );
    assert_eq!(desk.author.as_deref(), Some("u/walnut_and_wax"));
    assert_eq!(desk.engagement, Some(4821.0));
    assert!((desk.score.unwrap() - score::normalize(4821.0)).abs() < 1e-9);
    assert!(
        desk.image
            .as_deref()
            .unwrap()
            .starts_with("https://preview.redd.it/")
    );
    assert_eq!(desk.published.unwrap().timestamp(), 1797876000);

    let selfpost = &posts[1];
    assert_eq!(selfpost.url, selfpost.comments_url.clone().unwrap());
    assert!(
        selfpost
            .content_html
            .as_deref()
            .unwrap()
            .contains("tearout on the end grain &amp; I")
    );
    assert_eq!(selfpost.image, None);

    let filtered = parse::reddit_listing(&fixture("reddit_listing.json"), Some(500)).unwrap();
    let titles: Vec<_> = filtered.iter().map(|p| p.engagement.unwrap()).collect();
    assert_eq!(titles, vec![4821.0, 612.0]);
}

#[test]
fn hackernews_hits() {
    let posts = parse::hackernews_hits(&fixture("hn_algolia.json"), None).unwrap();
    assert_eq!(posts.len(), 4);
    let p = &posts[0];
    assert_eq!(p.guid, "hn:16582136");
    assert_eq!(p.title.as_deref(), Some("Stephen Hawking has died"));
    assert_eq!(p.url, "http://www.bbc.com/news/uk-43396008");
    assert_eq!(
        p.comments_url.as_deref(),
        Some("https://news.ycombinator.com/item?id=16582136")
    );
    assert_eq!(p.engagement, Some(6015.0));
    assert_eq!(p.author.as_deref(), Some("Cogito"));
    assert_eq!(p.published.unwrap().timestamp(), 1520999430);
    assert!(
        p.content_html
            .as_deref()
            .unwrap()
            .contains("6015 points, 436 comments")
    );
    assert!(
        parse::hackernews_hits(&fixture("hn_algolia.json"), Some(1_000_000))
            .unwrap()
            .is_empty()
    );
    // Text posts link to the discussion.
    let ask = br#"{"hits":[{"objectID":"1","title":"Ask HN: x?","url":null,"points":5,"story_text":"<p>Hi</p>","created_at_i":1}]}"#;
    let p = &parse::hackernews_hits(ask, None).unwrap()[0];
    assert_eq!(p.url, "https://news.ycombinator.com/item?id=1");
    assert!(p.content_html.as_deref().unwrap().starts_with("<p>Hi</p>"));
}

#[test]
fn mastodon_statuses() {
    let posts = parse::mastodon_statuses(&fixture("mastodon_statuses.json"), None).unwrap();
    assert_eq!(posts.len(), 4);
    for p in &posts {
        assert!(
            p.url.starts_with("https://mastodon.social/@Gargron/"),
            "{}",
            p.url
        );
        assert!(
            p.guid
                .starts_with("https://mastodon.social/users/Gargron/statuses/")
        );
        // Statuses have no titles: the author is shown instead.
        assert_eq!(p.title, None);
        assert_eq!(p.author_handle.as_deref(), Some("@Gargron@mastodon.social"));
        assert!(
            p.author_avatar
                .as_deref()
                .unwrap()
                .starts_with("https://files.mastodon.social/accounts/avatars/")
        );
        assert!(p.published.is_some());
        assert!(p.engagement.is_some());
    }
    assert_eq!(posts[0].engagement, Some(166.0 + 2.0 * 37.0));
    let popular = parse::mastodon_statuses(&fixture("mastodon_statuses.json"), Some(100)).unwrap();
    assert_eq!(popular.len(), 1);

    let tag = parse::mastodon_statuses(&fixture("mastodon_tag.json"), None).unwrap();
    assert!(!tag.is_empty());
    assert!(tag.iter().all(|p| p.author.is_some()));
    // Remote accounts keep their own instance in the handle.
    assert!(
        tag.iter()
            .any(|p| p.author_handle.as_deref() == Some("@habr@zhub.link"))
    );
    assert!(tag.iter().all(|p| p.author_avatar.is_some()));
}

#[test]
fn bluesky_feeds() {
    let posts = parse::bluesky_posts(&fixture("bluesky_author_feed.json"), None).unwrap();
    // Two own posts; the repost is skipped.
    assert_eq!(posts.len(), 2);
    for p in &posts {
        assert!(p.guid.starts_with("at://did:plc:"));
        assert!(p.url.starts_with("https://bsky.app/profile/did:plc:"));
        assert!(p.url.contains("/post/"));
        assert_eq!(p.title, None);
        assert_eq!(p.author_handle.as_deref(), Some("@pfrazee.com"));
        assert!(
            p.author_avatar
                .as_deref()
                .unwrap()
                .starts_with("https://cdn.bsky.app/img/avatar/")
        );
        assert!(p.engagement.unwrap() >= 65.0);
    }
    let html = posts[0].content_html.as_deref().unwrap();
    assert!(html.contains("Commenting things out until I find what"));

    let search = parse::bluesky_posts(&fixture("bluesky_search.json"), None).unwrap();
    assert_eq!(search.len(), 2);
    assert!(
        search[0]
            .image
            .as_deref()
            .unwrap()
            .starts_with("https://cdn.bsky.app/")
    );
    assert!(parse::bluesky_posts(b"{}", None).is_err());
}

fn kinds(results: &[sluice_channels::SearchResult]) -> Vec<&'static str> {
    results
        .iter()
        .map(|r| r.candidate.spec.kind().as_str())
        .collect()
}

#[test]
fn directory_results() {
    let bsky = parse::bluesky_actors(&fixture("bluesky_actors.json"));
    assert_eq!(bsky.len(), 3);
    assert_eq!(bsky[0].title, "The Verge");
    assert_eq!(
        bsky[0].site_url.as_deref(),
        Some("https://bsky.app/profile/theverge.com")
    );
    assert_eq!(kinds(&bsky), vec!["bluesky"; 3]);

    let masto = parse::mastodon_search(&fixture("mastodon_search.json"), "mastodon.social");
    // Lemmy groups are skipped; hashtags carry weekly use.
    assert!(masto.iter().all(|r| r.source == "mastodon"));
    let tags: Vec<&sluice_channels::SearchResult> = masto
        .iter()
        .filter(|r| matches!(&r.candidate.spec.config, ChannelConfig::Mastodon(m) if matches!(m.target, MastodonTarget::Hashtag { .. })))
        .collect();
    assert_eq!(tags.len(), 2);
    assert_eq!(tags[0].title, "#woodworking");
    assert!(
        tags[0]
            .description
            .as_deref()
            .unwrap()
            .ends_with("posts this week on mastodon.social")
    );
    for r in &masto {
        if let ChannelConfig::Mastodon(m) = &r.candidate.spec.config
            && let MastodonTarget::Account { id, .. } = &m.target
        {
            // Ids are only kept for accounts local to the directory server.
            assert_eq!(id.is_some(), m.instance == "mastodon.social");
            assert!(r.followers.is_some());
        }
    }

    let pods = parse::itunes_podcasts(&fixture("itunes_search.json"));
    assert_eq!(pods.len(), 3);
    assert_eq!(pods[0].title, "The Vergecast");
    // Podcasts are podcast channels, with their Apple id when the
    // directory gives one.
    match &pods[0].candidate.spec.config {
        ChannelConfig::Podcast(p) => assert_eq!(p.url, "https://feeds.megaphone.fm/vergecast"),
        other => panic!("{other:?}"),
    }

    let mut all = bsky;
    all.extend(pods);
    let ranked = parse::rank_search_results("The Verge", all);
    assert_eq!(ranked[0].title, "The Verge");
    // Guesses come last.
    let last: &Candidate = &ranked.last().unwrap().candidate;
    assert_eq!(ranked.last().unwrap().source, "guess");
    assert_eq!(
        last.spec.config,
        ChannelConfig::Rss(sluice_channels::RssConfig {
            url: "https://theverge.com/".into()
        })
    );
}
