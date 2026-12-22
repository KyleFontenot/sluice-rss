//! Thin entries (link aggregators, teasers, link-only social posts) get
//! their article fetched without the channel's full text being on.

use axum::Router;
use axum::http::{Method, StatusCode, header};
use axum::routing::get;
use serde_json::{Value, json};
use sluice_channels::FetchedPost;
use sluice_sources::{THIN_BACKFILL_PER_CYCLE, THIN_MAX_ATTEMPTS};
use sluice_store::{Ingest, NewEntry};

use crate::tests::TestApp;

const ARTICLE: &str = "Goblins now relays messages end to end encrypted, so the relay operator learns nothing about what passes through. ";

/// A Lobsters-like site on a random local port: `/rss` lists `items`
/// (link path, title), `/a/{slug}` is an article, anything else is a 404.
async fn site(items: &'static [(&'static str, &'static str)]) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let rss_base = base.clone();
    let rss = move || {
        let base = rss_base.clone();
        async move {
            let date = chrono::Utc::now().to_rfc2822();
            let body: String = items
                .iter()
                .enumerate()
                .map(|(i, (link, title))| {
                    let link = if link.starts_with("http") {
                        (*link).to_owned()
                    } else {
                        format!("{base}{link}")
                    };
                    format!(
                        "<item><title>{title}</title><link>{link}</link><guid>item-{i}</guid>\
                         <pubDate>{date}</pubDate><description>&lt;p&gt;&lt;a href=\"https://lobste.rs/s/x{i}/story\"&gt;Comments&lt;/a&gt;&lt;/p&gt;</description></item>"
                    )
                })
                .collect();
            (
                [(header::CONTENT_TYPE, "application/rss+xml")],
                format!(
                    "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Lobsters</title>\
                     <link>{base}/</link>{body}</channel></rss>"
                ),
            )
        }
    };
    let article = || async {
        let body = ARTICLE.repeat(20);
        (
            [(header::CONTENT_TYPE, "text/html")],
            format!(
                "<!doctype html><html><head><title>Goblins</title></head><body>\
                 <nav><a href=\"/\">Home</a></nav><article><h1>Goblins v0.19</h1>\
                 <p>{body}</p><p>{body}</p></article></body></html>"
            ),
        )
    };
    let app = Router::new()
        .route("/rss", get(rss))
        .route("/a/{slug}", get(article));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

struct Ctx {
    t: TestApp,
    bearer: String,
}

impl Ctx {
    async fn new() -> Self {
        let t = TestApp::new().await;
        let bearer = format!("Bearer {}", t.token().await);
        Self { t, bearer }
    }

    async fn call(&self, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
        let auth = [("authorization", self.bearer.as_str())];
        self.t.json(method, uri, &auth, body).await
    }

    async fn entries(&self, channel_id: i64) -> Vec<Value> {
        let (status, list) = self
            .call(
                Method::GET,
                &format!("/api/v1/entries?channel_id={channel_id}&direction=asc&order=id"),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{list}");
        list["entries"].as_array().unwrap().clone()
    }
}

#[tokio::test]
async fn aggregator_items_get_their_article_and_comments_link() {
    static ITEMS: &[(&str, &str)] = &[
        ("/a/goblins", "Spritely Goblins v0.19"),
        (
            "https://www.youtube.com/watch?v=2v4gI2tIaNg",
            "Jiggle physics in Excel",
        ),
        ("/gone", "A page that went away"),
    ];
    let c = Ctx::new().await;
    let base = site(ITEMS).await;
    let (status, channel) = c
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"url": format!("{base}/rss")}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{channel}");
    assert_eq!(channel["full_text"], false);
    let id = channel["id"].as_i64().unwrap();
    let entries = c.entries(id).await;
    assert_eq!(entries.len(), 3);

    // The article was fetched at once, though the channel's full text is off.
    let article = &entries[0];
    assert_eq!(article["full_text"], true, "{article}");
    assert_eq!(article["thin"], false);
    assert!(
        article["content"]
            .as_str()
            .unwrap()
            .contains("relay operator")
    );
    assert_eq!(article["comments_url"], "https://lobste.rs/s/x0/story");

    // A video: thin, nothing fetched, the boilerplate left out.
    let video = &entries[1];
    assert_eq!(
        (video["thin"].clone(), video["full_text"].clone()),
        (json!(true), json!(false))
    );
    assert_eq!(video["content"], "");
    assert_eq!(video["comments_url"], "https://lobste.rs/s/x1/story");
    let stored =
        c.t.store
            .entry(1, video["id"].as_i64().unwrap())
            .await
            .unwrap();
    assert!(
        stored.content.contains("Comments"),
        "kept as the feed sent it"
    );
    // Compatibility APIs get the content as stored.
    let auth = crate::tests::basic("kyle", crate::tests::PASSWORD);
    let (_, mf) =
        c.t.json(
            Method::GET,
            &format!("/v1/entries/{}", video["id"]),
            &[("authorization", auth.as_str())],
            Value::Null,
        )
        .await;
    assert!(mf["content"].as_str().unwrap().contains("Comments"), "{mf}");

    // A page that can't be fetched: tried at ingest, then by the backfill
    // until the attempts run out. The video is given up on at once.
    let gone =
        c.t.store
            .entry(1, entries[2]["id"].as_i64().unwrap())
            .await
            .unwrap();
    assert_eq!(gone.full_text_attempts, 1);
    let first = c.t.engine.backfill_thin().await.unwrap();
    assert_eq!((first.fetched, first.failed), (0, 2), "{first:?}");
    let video =
        c.t.store
            .entry(1, video["id"].as_i64().unwrap())
            .await
            .unwrap();
    assert_eq!(video.full_text_attempts, THIN_MAX_ATTEMPTS);
    let mut tries = 0;
    loop {
        let r = c.t.engine.backfill_thin().await.unwrap();
        if r.failed == 0 {
            break;
        }
        tries += r.failed;
        assert!(tries < 10, "never gives up");
    }
    let gone = c.t.store.entry(1, gone.id).await.unwrap();
    assert_eq!(gone.full_text_attempts, THIN_MAX_ATTEMPTS);
    assert_eq!(
        c.t.engine.backfill_thin().await.unwrap(),
        Default::default()
    );

    // Asking for it still works (and still fails) on demand.
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/api/v1/entries/{}/fetch-content", gone.id),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn backfill_is_bounded_per_pass() {
    static ITEMS: &[(&str, &str)] = &[];
    let c = Ctx::new().await;
    let base = site(ITEMS).await;
    let channel =
        c.t.store
            .create_channel(1, &format!("{base}/rss"), Some("Lobsters"), None)
            .await
            .unwrap();
    // Entries stored before Sluice looked for thin content: `thin` unknown.
    let now = sluice_core::time::now_string();
    let mut entries: Vec<NewEntry> = (0..THIN_BACKFILL_PER_CYCLE + 5)
        .map(|i| NewEntry {
            guid: format!("old-{i}"),
            url: format!("{base}/a/story-{i}"),
            title: format!("Story {i}"),
            content: format!(
                "<p><a href=\"https://lobste.rs/s/o{i}/story\" rel=\"noopener noreferrer\">Comments</a></p>"
            ),
            published_at: Some(now.clone()),
            ingest: Ingest::default(),
            ..NewEntry::default()
        })
        .collect();
    // One with real text, and one read: neither is fetched.
    entries[0].content = format!("<p>{}</p>", ARTICLE.repeat(4));
    entries[1].ingest.status = Some(sluice_store::EntryStatus::Read);
    c.t.store
        .upsert_entries(1, channel.id, &entries)
        .await
        .unwrap();

    let r = c.t.engine.backfill_thin().await.unwrap();
    let total = usize::try_from(THIN_BACKFILL_PER_CYCLE).unwrap() + 5;
    assert_eq!(r.classified, total - 1, "read entries aren't looked at");
    assert_eq!(r.found_thin, total - 2);
    assert_eq!(r.fetched, usize::try_from(THIN_BACKFILL_PER_CYCLE).unwrap());
    let r = c.t.engine.backfill_thin().await.unwrap();
    assert_eq!((r.classified, r.fetched, r.failed), (0, 3, 0));
    assert_eq!(
        c.t.engine.backfill_thin().await.unwrap(),
        Default::default()
    );

    let list = c.entries(channel.id).await;
    let long = list.iter().find(|e| e["title"] == "Story 0").unwrap();
    assert_eq!(
        (long["thin"].clone(), long["full_text"].clone()),
        (json!(false), json!(false))
    );
    let fetched = list.iter().find(|e| e["title"] == "Story 9").unwrap();
    assert_eq!(fetched["full_text"], true);
    assert_eq!(fetched["comments_url"], "https://lobste.rs/s/o9/story");
}

fn toot(guid: &str, html: &str) -> FetchedPost {
    let url = format!("https://mastodon.example/@ada/{guid}");
    serde_json::from_value(json!({
        "guid": guid, "url": url, "title": "toot", "author": "Ada",
        "content_html": html, "published": chrono::Utc::now().to_rfc3339(),
        "engagement": 3.0, "score": 1.0, "comments_url": url,
        "enclosures": [], "image": null
    }))
    .unwrap()
}

#[tokio::test]
async fn link_only_social_posts_keep_the_post_and_add_the_article() {
    static ITEMS: &[(&str, &str)] = &[];
    let c = Ctx::new().await;
    let base = site(ITEMS).await;
    let config =
        json!({"instance": "mastodon.example", "target": {"type": "account", "username": "ada"}});
    let channel =
        c.t.store
            .create_typed_channel(
                1,
                "https://mastodon.example/@ada#mastodon:x",
                Some("Ada"),
                Some("https://mastodon.example/@ada"),
                "mastodon",
                Some(&config.to_string()),
            )
            .await
            .unwrap();
    let posts = vec![
        toot(
            "1",
            &format!("<p>Good read: <a href=\"{base}/a/goblins\">goblins</a></p>"),
        ),
        toot("2", "<p>Snow on the tracks again, the train is late.</p>"),
        toot(
            "3",
            &format!(
                "<p>This one explains relays better than any spec I have read this year: <a href=\"{base}/a/relays\">relays</a></p>"
            ),
        ),
    ];
    c.t.engine
        .ingest_typed(&channel, &posts, false)
        .await
        .unwrap();
    let r = c.t.engine.backfill_thin().await.unwrap();
    assert_eq!((r.fetched, r.failed), (1, 0), "{r:?}");
    let list = c.entries(channel.id).await;
    let content = |i: usize| list[i]["content"].as_str().unwrap().to_owned();
    assert_eq!(list[0]["full_text"], true);
    assert!(content(0).contains("Good read") && content(0).contains("relay operator"));
    assert!(content(0).contains("<hr>"));
    for i in [1, 2] {
        assert_eq!(
            (list[i]["thin"].clone(), list[i]["full_text"].clone()),
            (json!(false), json!(false))
        );
    }
}
