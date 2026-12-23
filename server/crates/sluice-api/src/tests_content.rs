//! Content channels: extras on entries, podcast durations, playback
//! positions, the NASA key, and lookups for the new kinds.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::tests::TestApp;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../sluice-channels/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

async fn auth(t: &TestApp) -> String {
    format!("Bearer {}", t.token().await)
}

#[tokio::test]
async fn podcast_entries_carry_extras_durations_and_playback() {
    let t = TestApp::new().await;
    let bearer = auth(&t).await;
    let auth = [("authorization", bearer.as_str())];
    let config = json!({"url": "https://mp3s.nashownotes.com/pc20rss.xml"}).to_string();
    let channel = t
        .store
        .create_typed_channel(
            1,
            "https://mp3s.nashownotes.com/pc20rss.xml",
            Some("Podcasting 2.0"),
            None,
            "podcast",
            Some(&config),
        )
        .await
        .unwrap();
    let base = url::Url::parse("https://mp3s.nashownotes.com/pc20rss.xml").unwrap();
    let (_, posts) =
        sluice_channels::parse::podcast_feed(&fixture("podcast_pc20.xml"), &base).unwrap();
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
    let entries = list["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    let e = entries
        .iter()
        .find(|e| e["extra"]["duration"] == 5494)
        .expect("the newest episode");
    assert_eq!(e["extra"]["type"], "podcast");
    assert_eq!(e["duration_seconds"], 5494);
    assert!(
        e["enclosures"][0]["url"]
            .as_str()
            .unwrap()
            .ends_with(".mp3")
    );
    assert!(e.get("playback").is_none());
    let id = e["id"].as_i64().unwrap();

    // Playback: set, read with the entry and in the recent list, clear.
    let (status, row) = t
        .json(
            Method::PUT,
            &format!("/api/v1/entries/{id}/playback"),
            &auth,
            json!({"position": 125.5, "duration": 5494.0}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row["position"], 125.5);
    assert_eq!(row["finished"], false);
    let (_, one) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries/{id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(one["playback"]["position"], 125.5);
    let (_, recent) = t
        .json(Method::GET, "/api/v1/playback", &auth, Value::Null)
        .await;
    assert_eq!(recent["playback"][0]["entry_id"], id);

    // Near the end counts as finished, and leaves the recent list.
    let (_, row) = t
        .json(
            Method::PUT,
            &format!("/api/v1/entries/{id}/playback"),
            &auth,
            json!({"position": 5492.0, "duration": 5494.0}),
        )
        .await;
    assert_eq!(row["finished"], true);
    let (_, recent) = t
        .json(Method::GET, "/api/v1/playback", &auth, Value::Null)
        .await;
    assert_eq!(recent["playback"].as_array().unwrap().len(), 0);

    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/entries/999999/playback",
            &auth,
            json!({"position": 1.0}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = t
        .json(
            Method::PUT,
            &format!("/api/v1/entries/{id}/playback"),
            &auth,
            json!({"position": -3.0}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/entries/{id}/playback"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, one) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries/{id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert!(one.get("playback").is_none());
}

#[tokio::test]
async fn keyword_extras_refresh_without_duplicates() {
    let t = TestApp::new().await;
    let bearer = auth(&t).await;
    let auth = [("authorization", bearer.as_str())];
    let mut c = sluice_channels::KeywordConfig::new("sqlite");
    c.sources = vec![
        sluice_channels::KeywordSource::News,
        sluice_channels::KeywordSource::Hackernews,
    ];
    let config = serde_json::to_string(&c).unwrap();
    let channel = t
        .store
        .create_typed_channel(
            1,
            "https://news.google.com/search?q=sqlite#keyword:query=sqlite",
            Some("“sqlite”"),
            None,
            "keyword",
            Some(&config),
        )
        .await
        .unwrap();
    let hn = sluice_channels::parse::keyword_source(
        sluice_channels::KeywordSource::Hackernews,
        &c,
        &fixture("keyword_hn.json"),
        "https://hn.algolia.com/",
    )
    .unwrap();
    let first = sluice_channels::parse::keyword_merge(&c, vec![hn.clone()]);
    t.engine
        .ingest_typed(&channel, &first, false)
        .await
        .unwrap();
    // The next poll finds the top story in the news too.
    let mut news = hn[0].clone();
    news.extra = Some(json!({"type": "keyword", "query": "sqlite", "sources": ["news"]}));
    let second = sluice_channels::parse::keyword_merge(&c, vec![vec![news], hn.clone()]);
    t.engine
        .ingest_typed(&channel, &second, false)
        .await
        .unwrap();

    let (_, list) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}&limit=100", channel.id),
            &auth,
            Value::Null,
        )
        .await;
    let entries = list["entries"].as_array().unwrap();
    assert_eq!(entries.len(), first.len(), "no duplicates");
    let top = entries
        .iter()
        .find(|e| e["title"] == hn[0].title.as_deref().unwrap())
        .unwrap();
    assert_eq!(top["extra"]["sources"], json!(["news", "hackernews"]));
}

#[tokio::test]
async fn nasa_key_is_stored_never_shown() {
    let t = TestApp::new().await;
    let bearer = auth(&t).await;
    let auth = [("authorization", bearer.as_str())];
    let (_, before) = t
        .json(Method::GET, "/api/v1/integrations", &auth, Value::Null)
        .await;
    assert_eq!(before["nasa_api_key_set"], false);
    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/integrations",
            &auth,
            json!({"nasa_api_key": "not a key!"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, after) = t
        .json(
            Method::PUT,
            "/api/v1/integrations",
            &auth,
            json!({"nasa_api_key": "abcDEF1234567890"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["nasa_api_key_set"], true);
    assert!(!after.to_string().contains("abcDEF1234567890"));
    let (_, cleared) = t
        .json(
            Method::PUT,
            "/api/v1/integrations",
            &auth,
            json!({"nasa_api_key": null}),
        )
        .await;
    assert_eq!(cleared["nasa_api_key_set"], false);
}

#[tokio::test]
async fn lookups_of_content_kinds() {
    let t = TestApp::new().await;
    let bearer = auth(&t).await;
    let auth = [("authorization", bearer.as_str())];
    for (input, kind) in [
        ("apod", "apod"),
        ("on this day", "wikipedia"),
        ("https://letterboxd.com/dave/", "letterboxd"),
        (
            "https://bsky.app/profile/bsky.app/feed/whats-hot",
            "bluesky",
        ),
        (
            "https://podcasts.apple.com/us/podcast/the-daily/id1200361736",
            "podcast",
        ),
        ("watch: sqlite", "keyword"),
    ] {
        let (status, answer) = t
            .json(
                Method::POST,
                "/api/v1/channels/lookup",
                &auth,
                json!({"input": input}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{input}");
        assert_eq!(answer["candidates"][0]["kind"], kind, "{input}: {answer}");
    }
    // Goodreads: understood, explained, not offered.
    let (_, answer) = t
        .json(
            Method::POST,
            "/api/v1/channels/lookup",
            &auth,
            json!({"input": "https://www.goodreads.com/user/show/1234-someone"}),
        )
        .await;
    assert_eq!(answer["candidates"].as_array().unwrap().len(), 0);
    assert!(
        answer["notice"]
            .as_str()
            .unwrap()
            .starts_with("Goodreads removed its RSS feeds")
    );
}
