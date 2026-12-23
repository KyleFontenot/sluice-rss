//! Engine tests against a real local HTTP server.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use sluice_sources::{Engine, RefreshOutcome, SubscribeError};
use sluice_store::{EntryFilter, Store};

const RSS: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel>
<title>Shop Notes</title><link>http://example.invalid/</link>
<item><title>Sharpening chisels</title><link>http://example.invalid/1</link><guid>1</guid><description>Hone it</description></item>
<item><title>Glue-ups</title><link>http://example.invalid/2</link><guid>2</guid><description>Clamp it</description></item>
</channel></rss>"#;

async fn serve(hits: Arc<AtomicUsize>) -> String {
    let feed_hits = Arc::clone(&hits);
    let app = Router::new()
        .route(
            "/blog",
            get(|| async { Html(r#"<html><head><link rel="alternate" type="application/rss+xml" href="/feed.xml"></head></html>"#) }),
        )
        .route(
            "/feed.xml",
            get(move |headers: HeaderMap| {
                let hits = Arc::clone(&feed_hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if headers.get(header::IF_NONE_MATCH).is_some_and(|v| v == "\"v1\"") {
                        return StatusCode::NOT_MODIFIED.into_response();
                    }
                    ([(header::ETAG, "\"v1\""), (header::CONTENT_TYPE, "application/rss+xml")], RSS).into_response()
                }
            }),
        )
        .route("/plain", get(|| async { Html("<html><body>no feed link here</body></html>") }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn subscribe_via_page_then_refresh_with_etag() {
    let hits = Arc::new(AtomicUsize::new(0));
    let base = serve(Arc::clone(&hits)).await;
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "x", true).await.unwrap();
    let engine = Engine::new(
        store.clone(),
        30,
        2,
        sluice_net::FetchPolicy::unrestricted(),
    )
    .unwrap();

    // The page advertises the feed; Sluice follows it.
    let feed = engine
        .subscribe(user.id, &format!("{base}/blog"), &[], None)
        .await
        .unwrap();
    assert_eq!(feed.feed_url, format!("{base}/feed.xml"));
    assert_eq!(feed.title.as_deref(), Some("Shop Notes"));
    assert_eq!(feed.etag.as_deref(), Some("\"v1\""));
    let (total, _) = store
        .entries(user.id, &EntryFilter::default())
        .await
        .unwrap();
    assert_eq!(total, 2);

    // Subscribing again, by page or by feed URL, is refused.
    for url in [format!("{base}/blog"), format!("{base}/feed.xml")] {
        assert!(matches!(
            engine.subscribe(user.id, &url, &[], None).await,
            Err(SubscribeError::AlreadySubscribed(_))
        ));
    }

    // The next check sends the ETag and gets 304.
    let before = hits.load(Ordering::SeqCst);
    assert_eq!(engine.refresh(&feed).await, RefreshOutcome::NotModified);
    assert_eq!(hits.load(Ordering::SeqCst), before + 1);
}

#[tokio::test]
async fn no_feed_and_errors_back_off() {
    let base = serve(Arc::new(AtomicUsize::new(0))).await;
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "x", true).await.unwrap();
    let engine = Engine::new(
        store.clone(),
        30,
        2,
        sluice_net::FetchPolicy::unrestricted(),
    )
    .unwrap();

    // A site with no feed advertised and none at the common paths.
    let bare = Router::new().route(
        "/",
        get(|| async { Html("<html><body>no feeds here</body></html>") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bare_url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, bare).await.unwrap() });
    assert!(matches!(
        engine.subscribe(user.id, &bare_url, &[], None).await,
        Err(SubscribeError::NoFeed(_))
    ));

    // A page without a feed link still works when the site has a feed at a common path.
    let found = engine
        .subscribe(user.id, &format!("{base}/plain"), &[], None)
        .await
        .unwrap();
    assert!(found.feed_url.ends_with("/feed.xml"));

    let broken = store
        .create_channel(user.id, &format!("{base}/missing"), None, None)
        .await
        .unwrap();
    assert!(
        matches!(engine.refresh(&broken).await, RefreshOutcome::Failed(m) if m.contains("404"))
    );
    let after = store.channel(user.id, broken.id).await.unwrap();
    assert_eq!(after.error_count, 1);
    assert!(after.next_check_at.unwrap() > sluice_core::time::now_string());
}

#[tokio::test]
async fn opml_import_creates_channels_and_feeds() {
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "x", true).await.unwrap();
    let engine = Engine::new(
        store.clone(),
        30,
        2,
        sluice_net::FetchPolicy::unrestricted(),
    )
    .unwrap();
    let opml = r#"<?xml version="1.0"?><opml version="2.0"><head/><body>
        <outline text="Games"><outline text="A" xmlUrl="https://a.example/feed"/></outline>
        <outline text="B" xmlUrl="https://b.example/feed"/>
        <outline text="Bad" xmlUrl="ftp://nope"/>
    </body></opml>"#;
    let report = engine.import_opml(user.id, opml).await.unwrap();
    assert_eq!(
        (
            report.created,
            report.already_subscribed,
            report.invalid.len()
        ),
        (2, 0, 1)
    );
    let again = engine.import_opml(user.id, opml).await.unwrap();
    assert_eq!(again.already_subscribed, 2);

    let exported = engine.export_opml(user.id).await.unwrap();
    assert!(exported.contains("Games") && exported.contains("https://b.example/feed"));

    // Folders are Feeds; a feed in two folders joins both, and exports in both.
    let two = r#"<?xml version="1.0"?><opml version="2.0"><head/><body>
        <outline text="Morning"><outline text="A" xmlUrl="https://a.example/feed"/></outline>
        <outline text="games"><outline text="C" xmlUrl="https://c.example/feed"/></outline>
    </body></opml>"#;
    let report = engine.import_opml(user.id, two).await.unwrap();
    assert_eq!((report.created, report.already_subscribed), (1, 1));
    let feeds = store.feeds(user.id).await.unwrap();
    let titles: Vec<&str> = feeds.iter().map(|f| f.title.as_str()).collect();
    assert_eq!(titles, ["Uncategorized", "Games", "Morning"]);
    let a = store
        .channel_by_url(user.id, "https://a.example/feed")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.channel_feed_ids(a.id).await.unwrap(),
        [feeds[1].id, feeds[2].id]
    );
    let b = store
        .channel_by_url(user.id, "https://b.example/feed")
        .await
        .unwrap()
        .unwrap();
    assert!(store.channel_feed_ids(b.id).await.unwrap().is_empty());
    let exported = engine.export_opml(user.id).await.unwrap();
    assert_eq!(exported.matches("https://a.example/feed").count(), 2);
    let parsed = sluice_sources::opml::parse(&exported).unwrap();
    let b_out = parsed
        .iter()
        .find(|o| o.feed_url == "https://b.example/feed")
        .unwrap();
    assert_eq!(b_out.folder, None);
}
