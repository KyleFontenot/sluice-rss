//! World news: story entries in the native API (prominence, story object,
//! outlets), the outlet catalogue, and top stories leading a Feed's stream.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use sluice_channels::FetchedPost;

use crate::tests::TestApp;

/// The clustering fixture (and its background articles) as fetched posts,
/// the newest an hour ago.
fn posts() -> Vec<FetchedPost> {
    let mut raw: Vec<Value> = serde_json::from_str(include_str!(
        "../../sluice-channels/tests/fixtures/worldnews_articles.json"
    ))
    .unwrap();
    raw.extend(
        serde_json::from_str::<Vec<Value>>(include_str!(
            "../../sluice-channels/tests/fixtures/worldnews_background.json"
        ))
        .unwrap(),
    );
    let newest = raw
        .iter()
        .map(|a| a["published"].as_i64().unwrap())
        .max()
        .unwrap();
    let shift = chrono::Utc::now().timestamp() - 3600 - newest;
    raw.into_iter()
        .map(|a| {
            let t = chrono::DateTime::from_timestamp(a["published"].as_i64().unwrap() + shift, 0);
            serde_json::from_value(json!({
                "guid": a["key"], "url": a["url"], "title": a["title"], "author": null,
                "content_html": a["text"], "published": t, "engagement": null, "score": null,
                "comments_url": null, "enclosures": [], "image": null,
                "origin": format!("{}/{}", a["outlet"].as_str().unwrap(), a["region"].as_str().unwrap()),
            }))
            .unwrap()
        })
        .collect()
}

#[tokio::test]
async fn story_entries_in_the_api_and_the_stream() {
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let user = t.store.user_by_username("kyle").await.unwrap().unwrap();

    let (status, body) = t
        .json(Method::GET, "/api/v1/worldnews/outlets", &auth, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["outlets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["id"] == "bbc")
    );
    assert_eq!(body["defaults"]["min_outlets_for_top"], 3);

    // A busy plain channel and a World News channel, in one Feed.
    let news = t
        .store
        .create_typed_channel(
            user.id,
            "sluice:#worldnews:t",
            Some("World News"),
            None,
            "worldnews",
            Some("{}"),
        )
        .await
        .unwrap();
    t.engine.ingest_worldnews(&news, &posts()).await.unwrap();
    // The same article in another channel can be opened in place.
    let blog = t
        .store
        .create_typed_channel(
            user.id,
            "https://e.example/feed",
            Some("Blog"),
            None,
            "rss",
            None,
        )
        .await
        .unwrap();
    let (status, feed) = t
        .json(
            Method::POST,
            "/api/v1/feeds",
            &auth,
            json!({"title": "Morning"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{feed}");
    let feed_id = feed["id"].as_i64().unwrap();
    for c in [news.id, blog.id] {
        t.store.add_to_feed(user.id, feed_id, c).await.unwrap();
    }
    let now = chrono::Utc::now();
    let blog_posts: Vec<sluice_store::NewEntry> = (0..40)
        .map(|i| sluice_store::NewEntry {
            guid: format!("b{i}"),
            url: format!("https://e.example/{i}"),
            title: format!("Blog post {i}"),
            published_at: Some(sluice_core::time::format(
                now - chrono::Duration::minutes(i * 5),
            )),
            ..Default::default()
        })
        .collect();
    t.store
        .upsert_entries(user.id, blog.id, &blog_posts)
        .await
        .unwrap();

    let (_, list) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", news.id),
            &auth,
            Value::Null,
        )
        .await;
    let entries = list["entries"].as_array().unwrap();
    let red_cross = entries
        .iter()
        .find(|e| e["title"].as_str().unwrap().contains("Red Cross"))
        .expect("Red Cross story");
    assert_eq!(red_cross["prominence"], 3);
    let story = &red_cross["story"];
    assert_eq!(story["outlets_count"], 8);
    assert_eq!(story["outlets"].as_array().unwrap().len(), 9);
    assert_eq!(story["developing"], false);
    assert_eq!(story["summarized"], false);
    let first = &story["outlets"][0];
    assert!(first["name"].as_str().unwrap().len() > 2);
    assert!(first["url"].as_str().unwrap().starts_with("http"));
    assert!(first["entry_id"].is_null());

    // The top story leads the first page, ahead of newer blog posts.
    let (status, page) = t
        .json(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/stream?limit=20"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let first = &page["entries"][0];
    assert!(first["prominence"].as_i64().unwrap() >= 2, "{first}");
    assert!(first["story"].is_object());
    // Plain entries have prominence 0 and no story.
    let blog_entry = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["channel_id"] == blog.id)
        .unwrap();
    assert_eq!(blog_entry["prominence"], 0);
    assert!(blog_entry.get("story").is_none());
}
