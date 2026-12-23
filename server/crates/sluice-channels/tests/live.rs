//! Live checks against the real services. Not run by default:
//! `cargo test -p sluice-channels --test live -- --ignored --nocapture --test-threads=1`
//! Each makes a handful of requests.

use sluice_channels::*;

fn client() -> reqwest::Client {
    default_client()
}

async fn check(input: &str) -> (ChannelSpec, FetchOutcome) {
    let http = client();
    let spec = resolve_input(input, &http)
        .await
        .unwrap_or_else(|e| panic!("resolve {input}: {e}"));
    println!(
        "{input} → {} {} title={:?} site={:?} icon={:?}\n  fetch_url={:?}",
        spec.kind(),
        spec.config.config_json(),
        spec.title,
        spec.site_url,
        spec.icon_url,
        spec.fetch_url
    );
    let out = fetch(&spec, &http, &FetchState::default())
        .await
        .unwrap_or_else(|e| panic!("fetch {input}: {e}"));
    println!("  {} posts, note={:?}", out.posts.len(), out.note);
    for p in out.posts.iter().take(3) {
        println!(
            "  - {:?} {} engagement={:?} score={:?} published={:?}",
            p.title, p.url, p.engagement, p.score, p.published
        );
    }
    (spec, out)
}

#[tokio::test]
#[ignore]
async fn live_reddit() {
    // Reddit is set aside (resolve refuses it); the dormant fetcher is
    // still reachable with a spec built offline.
    let http = client();
    let spec = recognize("r/woodworking 100").remove(0).spec;
    match fetch(&spec, &http, &FetchState::default()).await {
        Ok(out) => {
            println!("reddit: {} posts, note={:?}", out.posts.len(), out.note);
            assert!(
                out.posts
                    .iter()
                    .all(|p| p.engagement.unwrap_or(0.0) >= 100.0)
            );
        }
        // Reddit refuses many server networks; the error must be the readable one.
        Err(e) => {
            println!("reddit refused: {e}");
            assert!(e.is_blocked(), "{e:?}");
            assert!(e.to_string().starts_with(REDDIT_BLOCKED_MESSAGE));
        }
    }
}

#[tokio::test]
#[ignore]
async fn live_youtube() {
    let (spec, out) = check("https://www.youtube.com/@veritasium").await;
    assert_eq!(
        spec.config,
        ChannelConfig::Youtube(YoutubeConfig {
            target: YoutubeTarget::Channel {
                id: "UCHnyfMqiRRG1u-2MsSQLbXA".into()
            },
            include_shorts: true,
        })
    );
    assert!(!out.posts.is_empty());
    assert!(out.posts.iter().any(|p| p.engagement.is_some()));
}

#[tokio::test]
#[ignore]
async fn live_github() {
    let (spec, out) = check("https://github.com/tauri-apps/tauri").await;
    assert!(matches!(&spec.config, ChannelConfig::Github(g) if g.track == GithubTrack::Releases));
    assert!(!out.posts.is_empty());
    assert_eq!(out.posts[0].score, Some(score::GITHUB_RELEASE));
}

#[tokio::test]
#[ignore]
async fn live_hackernews() {
    let (_, out) = check("hn 100").await;
    assert!(!out.posts.is_empty());
    assert!(out.posts.iter().all(|p| p.engagement.unwrap() >= 100.0));
}

#[tokio::test]
#[ignore]
async fn live_mastodon_account() {
    let (spec, out) = check("@Gargron@mastodon.social").await;
    assert!(
        matches!(&spec.config, ChannelConfig::Mastodon(m) if matches!(&m.target, MastodonTarget::Account { id: Some(_), .. }))
    );
    assert!(!out.posts.is_empty());
    assert!(out.posts[0].engagement.is_some());
}

#[tokio::test]
#[ignore]
async fn live_mastodon_hashtag() {
    let (_, out) = check("https://mastodon.social/tags/woodworking").await;
    assert!(!out.posts.is_empty());
}

#[tokio::test]
#[ignore]
async fn live_bluesky_account() {
    let (spec, out) = check("https://bsky.app/profile/pfrazee.com").await;
    assert!(
        matches!(&spec.config, ChannelConfig::Bluesky(b) if matches!(&b.target, BlueskyTarget::Account { actor, .. } if actor.starts_with("did:")))
    );
    assert!(!out.posts.is_empty());
}

#[tokio::test]
#[ignore]
async fn live_bluesky_hashtag() {
    let (_, out) = check("https://bsky.app/hashtag/rustlang").await;
    assert!(!out.posts.is_empty());
}

#[tokio::test]
#[ignore]
async fn live_rss_autodiscovery() {
    let (spec, out) = check("https://blog.rust-lang.org/").await;
    assert_eq!(spec.kind(), ChannelKind::Rss);
    assert!(!out.posts.is_empty());
}

#[tokio::test]
#[ignore]
async fn live_website_without_feed() {
    let url = std::env::var("SLUICE_LIVE_WEBSITE")
        .unwrap_or_else(|_| "https://paulgraham.com/articles.html".into());
    let (spec, out) = check(&url).await;
    assert_eq!(spec.kind(), ChannelKind::Website);
    assert!(!out.posts.is_empty());
    // A second poll with the returned state emits nothing new.
    let again = fetch(&spec, &client(), &out.state).await.unwrap();
    assert!(again.posts.is_empty() || again.not_modified);
}

#[tokio::test]
#[ignore]
async fn live_search() {
    let results = search("The Verge", &client()).await;
    for r in results.iter().take(8) {
        println!(
            "  {} [{}] {} followers={:?} — {}",
            r.title,
            r.source,
            r.candidate.spec.kind(),
            r.followers,
            r.candidate.label
        );
    }
    assert!(results.iter().any(|r| r.source == "bluesky"));
    assert!(results.iter().any(|r| r.source == "itunes"));
}

#[tokio::test]
#[ignore]
async fn live_lemmy_community() {
    let (spec, out) = check("!rust@programming.dev").await;
    assert_eq!(spec.kind(), ChannelKind::Lemmy);
    assert!(!out.posts.is_empty());
    assert!(out.posts.iter().all(|p| p.comments_url.is_some()));
}

#[tokio::test]
#[ignore]
async fn live_lemmy_community_moves_home_with_threshold() {
    // woodworking@lemmy.ca, asked for through lemmy.world.
    let (spec, out) = check("https://lemmy.world/c/woodworking@lemmy.ca 20").await;
    let ChannelConfig::Lemmy(c) = &spec.config else {
        panic!("{spec:?}")
    };
    assert_eq!(c.instance, "lemmy.ca");
    assert_eq!(c.min_score, Some(20));
    assert_eq!(
        spec.title.as_deref(),
        Some("Woodworking on lemmy.ca (20+ points)")
    );
    assert!(out.posts.iter().all(|p| p.engagement.unwrap() >= 20.0));
}

#[tokio::test]
#[ignore]
async fn live_lemmy_user() {
    let (spec, out) = check("@dessalines@lemmy.ml").await;
    assert_eq!(spec.kind(), ChannelKind::Lemmy);
    assert!(!out.posts.is_empty());
    assert!(
        out.posts
            .iter()
            .all(|p| p.author_handle.as_deref() == Some("@dessalines@lemmy.ml"))
    );
}

#[tokio::test]
#[ignore]
async fn live_lemmy_search() {
    let results = search("woodworking", &client()).await;
    for r in results.iter().take(8) {
        println!(
            "  {} [{}] {} followers={:?}",
            r.title, r.source, r.candidate.label, r.followers
        );
    }
    assert!(
        results
            .iter()
            .any(|r| r.source == "lemmy" && r.followers.unwrap_or(0) > 1000)
    );
}
