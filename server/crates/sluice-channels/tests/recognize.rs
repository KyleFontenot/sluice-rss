use sluice_channels::*;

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

fn sub(name: &str, sort: RedditSort, min: Option<i64>) -> ChannelConfig {
    ChannelConfig::Reddit(RedditConfig {
        target: RedditTarget::Subreddit { name: name.into() },
        sort,
        min_score: min,
        broker: None,
        limit: None,
        timeframe: None,
        interval_hours: None,
    })
}

fn lemmy_guess(name: &str) -> ChannelConfig {
    ChannelConfig::Lemmy(LemmyConfig {
        instance: "lemmy.world".into(),
        target: LemmyTarget::Community { name: name.into() },
        sort: None,
        min_score: None,
        include_nsfw: false,
    })
}

fn hn(list: HnList, min: Option<i64>) -> ChannelConfig {
    ChannelConfig::Hackernews(HackernewsConfig {
        list,
        min_score: min,
    })
}

fn gh(owner: &str, repo: &str, track: GithubTrack) -> ChannelConfig {
    ChannelConfig::Github(GithubConfig {
        owner: owner.into(),
        repo: repo.into(),
        track,
    })
}

fn yt(target: YoutubeTarget) -> ChannelConfig {
    ChannelConfig::Youtube(YoutubeConfig::new(target))
}

fn masto_account(instance: &str, user: &str) -> ChannelConfig {
    ChannelConfig::Mastodon(MastodonConfig {
        instance: instance.into(),
        target: MastodonTarget::Account {
            username: user.into(),
            id: None,
        },
        min_score: None,
    })
}

fn masto_tag(instance: &str, tag: &str) -> ChannelConfig {
    ChannelConfig::Mastodon(MastodonConfig {
        instance: instance.into(),
        target: MastodonTarget::Hashtag { tag: tag.into() },
        min_score: None,
    })
}

fn bsky(actor: &str) -> ChannelConfig {
    ChannelConfig::Bluesky(BlueskyConfig {
        target: BlueskyTarget::Account {
            actor: actor.into(),
            handle: None,
        },
        min_score: None,
    })
}

fn rss(url: &str) -> ChannelConfig {
    ChannelConfig::Rss(RssConfig { url: url.into() })
}

#[test]
fn reddit_inputs() {
    let hot = |n: &str| sub(n, RedditSort::Hot, None);
    for input in [
        "r/woodworking",
        "/r/woodworking",
        "/r/woodworking/",
        "https://www.reddit.com/r/woodworking/",
        "https://old.reddit.com/r/woodworking",
        "reddit.com/r/woodworking",
        "https://www.reddit.com/r/woodworking/.json",
        "https://www.reddit.com/r/woodworking/.rss",
        "https://np.reddit.com/r/woodworking",
    ] {
        // Reddit is set aside: still recognised (so clients can say why),
        // followed by a guess at the Lemmy community of the same name.
        assert_eq!(
            configs(input),
            vec![hot("woodworking"), lemmy_guess("woodworking")],
            "{input}"
        );
    }
    assert_eq!(recognize("r/woodworking")[1].confidence, Confidence::Guess);
    assert_eq!(first("r/rust+programming"), hot("rust+programming"));
    assert_eq!(
        first("https://www.reddit.com/r/woodworking/top/?t=week"),
        sub("woodworking", RedditSort::Top, None)
    );
    // A post URL still points at its subreddit, less surely.
    let post = &recognize("https://www.reddit.com/r/woodworking/comments/abc/my_desk/")[0];
    assert_eq!(post.spec.config, hot("woodworking"));
    assert_eq!(post.confidence, Confidence::Medium);

    let user = ChannelConfig::Reddit(RedditConfig {
        target: RedditTarget::User {
            name: "spez".into(),
        },
        sort: RedditSort::Hot,
        min_score: None,
        broker: None,
        limit: None,
        timeframe: None,
        interval_hours: None,
    });
    for input in [
        "u/spez",
        "/u/spez",
        "https://www.reddit.com/user/spez",
        "https://reddit.com/u/spez/submitted",
    ] {
        assert_eq!(first(input), user, "{input}");
    }
}

#[test]
fn reddit_thresholds_and_sorts() {
    assert_eq!(
        first("r/woodworking 500"),
        sub("woodworking", RedditSort::Hot, Some(500))
    );
    assert_eq!(
        first("r/woodworking 500+"),
        sub("woodworking", RedditSort::Hot, Some(500))
    );
    assert_eq!(
        first("r/woodworking >=1k"),
        sub("woodworking", RedditSort::Hot, Some(1000))
    );
    assert_eq!(
        first("r/woodworking 250 upvotes"),
        sub("woodworking", RedditSort::Hot, Some(250))
    );
    assert_eq!(
        first("r/woodworking top 1.5k"),
        sub("woodworking", RedditSort::Top, Some(1500))
    );
    assert_eq!(
        first("r/woodworking new"),
        sub("woodworking", RedditSort::New, None)
    );
    assert_eq!(
        first("https://www.reddit.com/r/woodworking/ 100"),
        sub("woodworking", RedditSort::Hot, Some(100))
    );
    // Two numbers, or junk words: not a threshold, so not this channel.
    assert!(
        recognize("r/woodworking 100 200")
            .iter()
            .all(|c| c.confidence == Confidence::Guess)
    );
}

#[test]
fn hackernews_inputs() {
    assert_eq!(configs("hn"), vec![hn(HnList::Front, None)]);
    assert_eq!(first("HN 100"), hn(HnList::Front, Some(100)));
    assert_eq!(first("hn show 50"), hn(HnList::Show, Some(50)));
    assert_eq!(first("hn ask"), hn(HnList::Ask, None));
    assert_eq!(first("hn best"), hn(HnList::Best, None));
    assert_eq!(first("hn newest 10+"), hn(HnList::Newest, Some(10)));
    assert_eq!(first("hackernews"), hn(HnList::Front, None));
    assert_eq!(
        first("Hacker News front page with 100+ points"),
        hn(HnList::Front, Some(100))
    );
    assert_eq!(
        first("https://news.ycombinator.com/"),
        hn(HnList::Front, None)
    );
    assert_eq!(
        first("https://news.ycombinator.com/news"),
        hn(HnList::Front, None)
    );
    assert_eq!(
        first("news.ycombinator.com/newest"),
        hn(HnList::Newest, None)
    );
    assert_eq!(
        first("https://news.ycombinator.com/show"),
        hn(HnList::Show, None)
    );
    assert_eq!(
        first("https://news.ycombinator.com/ask"),
        hn(HnList::Ask, None)
    );
    assert_eq!(
        first("https://news.ycombinator.com/best 200"),
        hn(HnList::Best, Some(200))
    );
    let c = &recognize("hn 100")[0];
    assert_eq!(
        c.spec.title.as_deref(),
        Some("Hacker News front page (100+ points)")
    );
}

#[test]
fn youtube_inputs() {
    let handle = yt(YoutubeTarget::Handle {
        handle: "veritasium".into(),
    });
    assert_eq!(
        configs("https://www.youtube.com/@veritasium"),
        vec![handle.clone()]
    );
    assert_eq!(first("youtube.com/@veritasium/videos"), handle);
    assert_eq!(first("https://m.youtube.com/@veritasium"), handle);
    assert_eq!(first("@veritasium"), handle);
    let channel = yt(YoutubeTarget::Channel {
        id: "UCHnyfMqiRRG1u-2MsSQLbXA".into(),
    });
    assert_eq!(
        first("https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA"),
        channel
    );
    assert_eq!(first("UCHnyfMqiRRG1u-2MsSQLbXA"), channel);
    assert_eq!(
        first("https://www.youtube.com/feeds/videos.xml?channel_id=UCHnyfMqiRRG1u-2MsSQLbXA"),
        channel
    );
    assert_eq!(
        first("https://www.youtube.com/c/veritasium"),
        yt(YoutubeTarget::Custom {
            path: "c/veritasium".into()
        })
    );
    assert_eq!(
        first("https://www.youtube.com/user/1veritasium"),
        yt(YoutubeTarget::Custom {
            path: "user/1veritasium".into()
        })
    );
    let playlist = yt(YoutubeTarget::Playlist {
        id: "PLkahZjV5wKe8w9GHVUXLhkBnmtj-ib4cq".into(),
    });
    assert_eq!(
        first("https://www.youtube.com/playlist?list=PLkahZjV5wKe8w9GHVUXLhkBnmtj-ib4cq"),
        playlist
    );
    assert_eq!(
        first("https://www.youtube.com/watch?v=abc&list=PLkahZjV5wKe8w9GHVUXLhkBnmtj-ib4cq"),
        playlist
    );
}

#[test]
fn github_inputs() {
    let releases = gh("tauri-apps", "tauri", GithubTrack::Releases);
    assert_eq!(
        configs("https://github.com/tauri-apps/tauri"),
        vec![
            releases.clone(),
            gh("tauri-apps", "tauri", GithubTrack::Tags),
            gh("tauri-apps", "tauri", GithubTrack::Commits { branch: None }),
        ]
    );
    assert_eq!(first("github.com/tauri-apps/tauri.git"), releases);
    assert_eq!(
        configs("https://github.com/tauri-apps/tauri/releases"),
        vec![releases.clone()]
    );
    assert_eq!(
        first("https://github.com/tauri-apps/tauri/releases.atom"),
        releases
    );
    assert_eq!(
        first("https://github.com/tauri-apps/tauri/releases/tag/v2.0.0"),
        releases
    );
    assert_eq!(
        first("https://github.com/tauri-apps/tauri/tags"),
        gh("tauri-apps", "tauri", GithubTrack::Tags)
    );
    assert_eq!(
        first("https://github.com/tauri-apps/tauri/commits"),
        gh("tauri-apps", "tauri", GithubTrack::Commits { branch: None })
    );
    assert_eq!(
        first("https://github.com/tauri-apps/tauri/commits/dev"),
        gh(
            "tauri-apps",
            "tauri",
            GithubTrack::Commits {
                branch: Some("dev".into())
            }
        )
    );
    assert_eq!(
        first("https://github.com/tauri-apps/tauri/commits/dev.atom"),
        gh(
            "tauri-apps",
            "tauri",
            GithubTrack::Commits {
                branch: Some("dev".into())
            }
        )
    );
    assert_eq!(
        first("https://github.com/tauri-apps/tauri/tree/release/v2"),
        gh(
            "tauri-apps",
            "tauri",
            GithubTrack::Commits {
                branch: Some("release/v2".into())
            }
        )
    );
    assert_eq!(first("github:tauri-apps/tauri"), releases);
    assert_eq!(first("gh:tauri-apps/tauri"), releases);
    let bare = &recognize("tauri-apps/tauri")[0];
    assert_eq!(bare.spec.config, releases);
    assert_eq!(bare.confidence, Confidence::Low);
    // Not repositories.
    assert!(
        !configs("https://github.com/features/actions")
            .iter()
            .any(|c| c.kind() == ChannelKind::Github)
    );
    assert!(
        !configs("https://github.com/tauri-apps")
            .iter()
            .any(|c| c.kind() == ChannelKind::Github)
    );
}

#[test]
fn mastodon_inputs() {
    let gargron = masto_account("mastodon.social", "Gargron");
    assert_eq!(configs("@Gargron@mastodon.social"), vec![gargron.clone()]);
    assert_eq!(first("Gargron@mastodon.social"), gargron);
    assert_eq!(
        configs("https://mastodon.social/@Gargron"),
        vec![gargron.clone()]
    );
    assert_eq!(first("https://mastodon.social/@Gargron.rss"), gargron);
    // A remote profile viewed through another server.
    assert_eq!(
        first("https://fosstodon.org/@Gargron@mastodon.social"),
        gargron
    );
    // An unknown server: Mastodon first, then the generic readings.
    let kinds: Vec<ChannelKind> = configs("https://social.example.net/@alice")
        .iter()
        .map(|c| c.kind())
        .collect();
    assert_eq!(
        kinds,
        vec![
            ChannelKind::Mastodon,
            ChannelKind::Rss,
            ChannelKind::Website
        ]
    );

    let tag = masto_tag("mastodon.social", "rust");
    assert_eq!(
        configs("https://mastodon.social/tags/rust"),
        vec![tag.clone()]
    );
    assert_eq!(first("#rust@mastodon.social"), tag);
    assert_eq!(first("@Gargron@mastodon.social 50"), {
        let mut c = gargron.clone();
        if let ChannelConfig::Mastodon(m) = &mut c {
            m.min_score = Some(50);
        }
        c
    });
}

#[test]
fn bluesky_inputs() {
    assert_eq!(
        configs("https://bsky.app/profile/pfrazee.com"),
        vec![bsky("pfrazee.com")]
    );
    assert_eq!(
        first("https://bsky.app/profile/pfrazee.com/rss"),
        bsky("pfrazee.com")
    );
    assert_eq!(first("@pfrazee.com"), bsky("pfrazee.com"));
    assert_eq!(first("jay.bsky.social"), bsky("jay.bsky.social"));
    assert_eq!(first("@jay.bsky.social"), bsky("jay.bsky.social"));
    assert_eq!(
        first("did:plc:ragtjsm2j2vknwkz3zp4oxrd"),
        bsky("did:plc:ragtjsm2j2vknwkz3zp4oxrd")
    );
    let tag = ChannelConfig::Bluesky(BlueskyConfig {
        target: BlueskyTarget::Hashtag { tag: "rust".into() },
        min_score: None,
    });
    assert_eq!(first("https://bsky.app/hashtag/rust"), tag);
    // A bare hashtag: Bluesky, then Mastodon's biggest server.
    assert_eq!(
        configs("#rust"),
        vec![tag, masto_tag("mastodon.social", "rust")]
    );
}

#[test]
fn platform_feed_conventions() {
    assert_eq!(
        configs("https://simonwillison.substack.com/p/some-post"),
        vec![rss("https://simonwillison.substack.com/feed")]
    );
    assert_eq!(
        first("https://medium.com/@someone"),
        rss("https://medium.com/feed/@someone")
    );
    assert_eq!(
        first("https://medium.com/@someone/a-post-123"),
        rss("https://medium.com/feed/@someone")
    );
    assert_eq!(
        first("https://medium.com/better-programming"),
        rss("https://medium.com/feed/better-programming")
    );
    assert_eq!(
        first("https://example.blogspot.com/"),
        rss("https://example.blogspot.com/feeds/posts/default")
    );
    assert_eq!(
        first("staff.tumblr.com"),
        rss("https://staff.tumblr.com/rss")
    );
    assert_eq!(
        first("https://someone.wordpress.com/"),
        rss("https://someone.wordpress.com/feed/")
    );
}

#[test]
fn generic_urls() {
    let c = recognize("https://example.com/blog/");
    let kinds: Vec<ChannelKind> = c.iter().map(|c| c.spec.kind()).collect();
    assert_eq!(kinds, vec![ChannelKind::Rss, ChannelKind::Website]);
    assert_eq!(c[0].spec.config, rss("https://example.com/blog/"));
    assert_eq!(first("example.com"), rss("https://example.com/"));
    assert_eq!(
        first("blog.example.co.uk/feed.xml"),
        rss("https://blog.example.co.uk/feed.xml")
    );
    assert_eq!(
        first("http://example.com/rss"),
        rss("http://example.com/rss")
    );
    // hnrss and other feed URLs stay plain feeds.
    assert_eq!(
        first("https://hnrss.org/frontpage?points=100"),
        rss("https://hnrss.org/frontpage?points=100")
    );
    // A YouTube video is not a channel; it falls back to the generic reading.
    assert_eq!(
        first("https://www.youtube.com/watch?v=dQw4w9WgXcQ").kind(),
        ChannelKind::Rss
    );
}

#[test]
fn bare_names_are_guesses() {
    let c = recognize("woodworking");
    assert_eq!(
        c.iter().map(|c| c.spec.config.clone()).collect::<Vec<_>>(),
        vec![lemmy_guess("woodworking"), rss("https://woodworking.com/")]
    );
    assert!(c.iter().all(|c| c.confidence == Confidence::Guess));
    assert!(is_name_query("woodworking"));
    assert!(is_name_query("The Verge"));
    assert_eq!(configs("The Verge"), vec![rss("https://theverge.com/")]);
    assert_eq!(first("woodworking 500"), {
        let mut c = lemmy_guess("woodworking");
        if let ChannelConfig::Lemmy(l) = &mut c {
            l.min_score = Some(500);
        }
        c
    });
    assert!(!is_name_query("r/woodworking"));
    assert!(!is_name_query("https://example.com"));
}

#[test]
fn garbage() {
    for input in [
        "",
        "   ",
        "@",
        "#",
        "r/",
        "u/x",
        "r/this-has-dashes",
        "ftp://example.com/feed",
        "javascript:alert(1)",
        "https://",
        "@@@",
        "#123",
        "a/b/c/d e",
        "!!!",
        "<script>",
        "@user@not a host",
        "this is a sentence that is far too long to be a channel name at all",
    ] {
        let c = recognize(input);
        assert!(
            c.iter().all(|c| c.confidence == Confidence::Guess),
            "{input:?} gave {c:?}"
        );
    }
    assert!(recognize("").is_empty());
    assert!(recognize("ftp://example.com/feed").is_empty());
    assert!(recognize("<script>").is_empty());
}

#[test]
fn config_round_trips_through_db_columns() {
    for input in [
        "r/woodworking 500",
        "hn show 50",
        "https://www.youtube.com/@veritasium",
        "https://github.com/tauri-apps/tauri/commits/dev",
        "@Gargron@mastodon.social",
        "#rust",
        "https://example.com/",
    ] {
        for c in recognize(input) {
            let kind = c.spec.kind();
            let json = c.spec.config.config_json();
            let kind_text = kind.to_string();
            let back = ChannelConfig::from_parts(kind_text.parse().unwrap(), json.clone()).unwrap();
            assert_eq!(back, c.spec.config, "{input} → {json}");
        }
    }
    let json = first("r/woodworking 500").config_json();
    assert_eq!(
        json,
        serde_json::json!({"target": {"type": "subreddit", "name": "woodworking"}, "sort": "hot", "min_score": 500})
    );
    // Missing optional fields default.
    let c = ChannelConfig::from_parts(ChannelKind::Hackernews, serde_json::json!({})).unwrap();
    assert_eq!(c, hn(HnList::Front, None));
    assert!(
        ChannelConfig::from_parts(ChannelKind::Github, serde_json::json!({"owner": "x"})).is_err()
    );
    assert!("nope".parse::<ChannelKind>().is_err());
}
