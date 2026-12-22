//! Social posts: no titles, authors with avatars and handles, brands.

use axum::Router;
use axum::http::{Method, StatusCode, header};
use axum::routing::get;
use serde_json::{Value, json};
use sluice_channels::FetchedPost;

use crate::tests::TestApp;

/// A Mastodon account's RSS feed, as `/@Gargron.rss` serves it.
const MASTODON_RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel>
  <title>Eugen Rochko</title>
  <link>https://mastodon.social/@Gargron</link>
  <image><url>https://files.mastodon.social/avatars/1.png</url><title>Eugen Rochko</title><link>https://mastodon.social/@Gargron</link></image>
  <item>
    <guid isPermaLink="true">https://mastodon.social/@Gargron/1</guid>
    <link>https://mastodon.social/@Gargron/1</link>
    <pubDate>Sun, 20 Dec 2026 13:20:56 +0000</pubDate>
    <description>&lt;p&gt;Somehow it&amp;#39;s been a year since I stepped down. How time flies.&lt;/p&gt;</description>
  </item>
</channel></rss>"#;

fn status(guid: &str, text: &str, avatar: &str) -> FetchedPost {
    serde_json::from_value(json!({
        "guid": guid,
        "url": format!("https://mastodon.social/@Gargron/{guid}"),
        "title": null,
        "author": "Eugen Rochko",
        "content_html": format!("<p>{text}</p>"),
        "published": "2026-12-20T10:00:00Z",
        "engagement": 10.0,
        "score": 1.0,
        "comments_url": null,
        "enclosures": [],
        "image": null,
        "author_avatar": avatar,
        "author_handle": "@Gargron@mastodon.social",
    }))
    .unwrap()
}

#[tokio::test]
async fn mastodon_posts_have_authors_not_titles() {
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let config = json!({"instance": "mastodon.social",
                        "target": {"type": "account", "username": "Gargron", "id": "1"}})
    .to_string();
    let channel = t
        .store
        .create_typed_channel(
            1,
            "https://mastodon.social/@Gargron#mastodon:instance=mastodon.social",
            Some("Eugen Rochko"),
            Some("https://mastodon.social/@Gargron"),
            "mastodon",
            Some(&config),
        )
        .await
        .unwrap();
    let text = "A rather long status about decentralised social networks, \
                moderation, and what a year away from running things teaches you";
    let posts = vec![status("1", text, "https://files.mastodon.social/a.png")];
    t.engine
        .ingest_typed(&channel, &posts, false)
        .await
        .unwrap();

    let (_, list) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", channel.id),
            &auth,
            Value::Null,
        )
        .await;
    let e = &list["entries"][0];
    assert_eq!(e["title"], "", "{e}");
    assert_eq!(e["is_social"], true);
    assert_eq!(e["author"], "Eugen Rochko");
    assert_eq!(e["author_handle"], "@Gargron@mastodon.social");
    assert_eq!(e["author_avatar"], "https://files.mastodon.social/a.png");

    // The next poll carries a new avatar: posts already stored follow it.
    let posts = vec![status("1", text, "https://files.mastodon.social/b.png")];
    t.engine
        .ingest_typed(&channel, &posts, false)
        .await
        .unwrap();
    let id = e["id"].as_i64().unwrap();
    let (_, e) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries/{id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(e["author_avatar"], "https://files.mastodon.social/b.png");

    let (_, c) = t
        .json(
            Method::GET,
            &format!("/api/v1/channels/{}", channel.id),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(
        (c["brand"].as_str(), c["is_social"].as_bool()),
        (Some("mastodon"), Some(true))
    );

    // Miniflux clients need a title: the start of the text.
    let (_, created) = t
        .json(
            Method::POST,
            "/api/v1/tokens",
            &auth,
            json!({"name": "Miniflux app"}),
        )
        .await;
    let key = created["token"].as_str().unwrap().to_owned();
    let mf = [("x-auth-token", key.as_str())];
    let (_, list) = t.json(Method::GET, "/v1/entries", &mf, Value::Null).await;
    let title = list["entries"][0]["title"].as_str().unwrap();
    assert!(
        title.starts_with("A rather long status about") && title.ends_with('…'),
        "{title}"
    );
    assert!(title.chars().count() <= 81, "{title}");
}

#[tokio::test]
async fn mastodon_rss_feeds_are_social_posts() {
    let app = Router::new().route(
        "/@Gargron.rss",
        get(|| async {
            (
                [(header::CONTENT_TYPE, "application/rss+xml")],
                MASTODON_RSS,
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let feed_url = format!("http://{addr}/@Gargron.rss");

    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let (status, channel) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": feed_url}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{channel}");
    assert_eq!(channel["brand"], "mastodon");
    assert_eq!(channel["is_social"], true);

    let (_, list) = t
        .json(Method::GET, "/api/v1/entries", &auth, Value::Null)
        .await;
    let e = &list["entries"][0];
    assert_eq!(e["title"], "", "{e}");
    assert_eq!(e["is_social"], true);
    assert_eq!(e["author"], "Eugen Rochko");
    assert_eq!(
        e["author_handle"],
        format!("@Gargron@{addr}").split(':').next().unwrap()
    );
    assert_eq!(
        e["author_avatar"],
        "https://files.mastodon.social/avatars/1.png"
    );
}

#[tokio::test]
async fn ordinary_channels_have_brands_and_titles() {
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let feed_url = crate::tests::feed_server().await;
    let (_, channel) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": feed_url}),
        )
        .await;
    assert_eq!(channel["brand"], "rss");
    assert_eq!(channel["is_social"], false);
    let (_, list) = t
        .json(Method::GET, "/api/v1/entries", &auth, Value::Null)
        .await;
    for e in list["entries"].as_array().unwrap() {
        assert_eq!(e["is_social"], false);
        assert!(!e["title"].as_str().unwrap().is_empty());
        assert_eq!(e["author_avatar"], Value::Null);
    }
}
