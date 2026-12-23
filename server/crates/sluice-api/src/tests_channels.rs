//! Typed channels, composed Feed streams, Feed previews and integrations.
//! Channel types with fixed public endpoints (Hacker News, Reddit...) can't
//! be pointed at a local server, so their ingest is tested with fetched
//! posts built here, and lookups with inputs `recognize` handles offline.

use axum::Router;
use axum::http::{Method, StatusCode, header};
use axum::routing::get;
use serde_json::{Value, json};
use sluice_channels::FetchedPost;
use sluice_store::{Channel, EntryStatus, NewEntry};

use crate::tests::{TestApp, feed_server};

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

    fn user_id(&self) -> i64 {
        1
    }

    async fn hn_channel(&self, min_score: i64) -> Channel {
        let config = json!({"list": "front", "min_score": min_score}).to_string();
        self.t
            .store
            .create_typed_channel(
                self.user_id(),
                &format!(
                    "https://news.ycombinator.com/#hackernews:list=front&min_score={min_score}"
                ),
                Some("Hacker News"),
                Some("https://news.ycombinator.com/"),
                "hackernews",
                Some(&config),
            )
            .await
            .unwrap()
    }
}

fn post(guid: &str, title: &str, engagement: f64, published: &str) -> FetchedPost {
    serde_json::from_value(json!({
        "guid": guid,
        "url": format!("https://example.com/{guid}"),
        "title": title,
        "author": "pg",
        "content_html": format!("<p onclick=\"steal()\">{title}<script>alert(1)</script></p>"),
        "published": published,
        "engagement": engagement,
        "score": engagement.ln_1p(),
        "comments_url": format!("https://news.ycombinator.com/item?id={guid}"),
        "enclosures": [],
        "image": null,
    }))
    .unwrap()
}

#[tokio::test]
async fn lookup_recognizes_offline_and_marks_subscribed() {
    let c = Ctx::new().await;
    let (status, body) = c
        .call(
            Method::POST,
            "/api/v1/channels/lookup",
            json!({"input": "hn 100"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = &body["candidates"][0];
    assert_eq!(first["kind"], "hackernews");
    assert_eq!(first["spec"]["config"]["config"]["min_score"], 100);
    assert_eq!(first["subscribed_channel_id"], Value::Null);
    // Not a bare name, so no directory search.
    assert_eq!(body["results"], json!([]));

    let channel = c.hn_channel(100).await;
    let (_, body) = c
        .call(
            Method::POST,
            "/api/v1/channels/lookup",
            json!({"input": "hn 100"}),
        )
        .await;
    assert_eq!(body["candidates"][0]["subscribed_channel_id"], channel.id);

    let (_, body) = c
        .call(
            Method::POST,
            "/api/v1/channels/lookup",
            json!({"input": "!woodworking@lemmy.ca 50"}),
        )
        .await;
    let first = &body["candidates"][0];
    assert_eq!(first["kind"], "lemmy");
    assert_eq!(first["spec"]["config"]["config"]["min_score"], 50);
    assert_eq!(
        first["spec"]["title"],
        "Woodworking on lemmy.ca (50+ points)"
    );
    assert_eq!(body["notice"], Value::Null);

    let (status, _) = c
        .call(
            Method::POST,
            "/api/v1/channels/lookup",
            json!({"input": "  "}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn typed_posts_are_sanitised_and_engagement_refreshes_without_touching_state() {
    let c = Ctx::new().await;
    let (_, rule) = c
        .call(
            Method::POST,
            "/api/v1/rules",
            json!({"name": "No crypto", "field": "title", "match_type": "words",
                   "pattern": "crypto", "action": "mute"}),
        )
        .await;
    assert!(rule["id"].is_i64(), "{rule}");
    let channel = c.hn_channel(100).await;
    let posts = vec![
        post(
            "1",
            "Show HN: a Rust feed reader",
            150.0,
            "2026-12-20T10:00:00Z",
        ),
        post("2", "Crypto is back", 300.0, "2026-12-20T11:00:00Z"),
    ];
    let out =
        c.t.engine
            .ingest_typed(&channel, &posts, false)
            .await
            .unwrap();
    assert_eq!(out.inserted, 2);

    let (_, list) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", channel.id),
            Value::Null,
        )
        .await;
    let entries = list["entries"].as_array().unwrap();
    // The rule muted the second post.
    assert_eq!(entries.len(), 1, "{list}");
    let e = &entries[0];
    assert_eq!(e["title"], "Show HN: a Rust feed reader");
    assert_eq!(e["engagement"], 150.0);
    let content = e["content"].as_str().unwrap();
    assert!(
        !content.contains("script") && !content.contains("onclick"),
        "{content}"
    );
    let id = e["id"].as_i64().unwrap();
    c.call(
        Method::POST,
        "/api/v1/entries/state",
        json!({"ids": [id], "status": "read", "starred": true}),
    )
    .await;

    // The next poll returns the same story with more points, plus a new one.
    let posts = vec![
        post(
            "1",
            "Show HN: a Rust feed reader",
            420.0,
            "2026-12-20T10:00:00Z",
        ),
        post("3", "Ask HN: woodworking", 120.0, "2026-12-20T12:00:00Z"),
    ];
    let out =
        c.t.engine
            .ingest_typed(&channel, &posts, false)
            .await
            .unwrap();
    assert_eq!(out.inserted, 1);
    let e = c.t.store.entry(1, id).await.unwrap();
    assert_eq!(e.engagement, Some(420.0));
    assert_eq!((e.status(), e.starred), (EntryStatus::Read, true));
    // The muted post stays muted (rules aren't run again).
    let (_, filtered) = c
        .call(Method::GET, "/api/v1/entries?filtered=true", Value::Null)
        .await;
    assert_eq!(filtered["entries"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn channel_config_patch_and_json() {
    let c = Ctx::new().await;
    let channel = c.hn_channel(100).await;
    let uri = format!("/api/v1/channels/{}", channel.id);
    let (status, body) = c.call(Method::GET, &uri, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["channel_type"], "hackernews");
    assert_eq!(body["config"], json!({"list": "front", "min_score": 100}));
    c.t.store
        .set_fetch_state(channel.id, Some("{\"etag\":\"x\"}"))
        .await
        .unwrap();

    let (status, body) = c
        .call(Method::PATCH, &uri, json!({"config": {"min_score": 500}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["config"], json!({"list": "front", "min_score": 500}));
    assert_eq!(
        body["url"],
        "https://news.ycombinator.com/#hackernews:list=front&min_score=500"
    );
    let stored = c.t.store.channel(1, channel.id).await.unwrap();
    assert_eq!(stored.fetch_state, None);

    // Removing the threshold.
    let (_, body) = c
        .call(Method::PATCH, &uri, json!({"config": {"min_score": null}}))
        .await;
    assert_eq!(body["config"], json!({"list": "front"}));

    let (status, _) = c
        .call(Method::PATCH, &uri, json!({"config": {"list": "nonsense"}}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Plain feeds have no config.
    let feed_url = feed_server().await;
    let (_, rss) = c
        .call(Method::POST, "/api/v1/channels", json!({"url": feed_url}))
        .await;
    assert_eq!(
        (rss["channel_type"].as_str(), &rss["config"]),
        (Some("rss"), &Value::Null)
    );
    let (status, _) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{}", rss["id"]),
            json!({"config": {"min_score": 1}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn auto_titles_follow_config_changes() {
    let c = Ctx::new().await;
    let channel = c.hn_channel(100).await;
    let uri = format!("/api/v1/channels/{}", channel.id);
    // a title Sluice made from the config
    c.t.store
        .update_channel(
            1,
            channel.id,
            sluice_store::ChannelUpdate {
                title: Some("Hacker News front page (100+ points)".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (status, body) = c
        .call(Method::PATCH, &uri, json!({"config": {"min_score": 150}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "Hacker News front page (150+ points)");
    let (_, body) = c
        .call(Method::PATCH, &uri, json!({"config": {"min_score": null}}))
        .await;
    assert_eq!(body["title"], "Hacker News front page");
    // one left behind by an earlier threshold (before titles followed) too
    c.t.store
        .update_channel(
            1,
            channel.id,
            sluice_store::ChannelUpdate {
                title: Some("Hacker News front page (120+ points)".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (_, body) = c
        .call(Method::PATCH, &uri, json!({"config": {"min_score": 200}}))
        .await;
    assert_eq!(body["title"], "Hacker News front page (200+ points)");
    // a title the user chose stays, even when sent along with a config change
    let (_, body) = c
        .call(
            Method::PATCH,
            &uri,
            json!({"title": "Big HN", "config": {"min_score": 300}}),
        )
        .await;
    assert_eq!(body["title"], "Big HN");
    let (_, body) = c
        .call(Method::PATCH, &uri, json!({"config": {"min_score": 500}}))
        .await;
    assert_eq!(body["title"], "Big HN");
}

#[tokio::test]
async fn lookup_finds_a_channel_by_the_handle_it_was_added_with() {
    let c = Ctx::new().await;
    let handle = "https://www.youtube.com/@veritasium";
    let lookup = |input: &'static str| {
        let c = &c;
        async move {
            let (_, body) = c
                .call(
                    Method::POST,
                    "/api/v1/channels/lookup",
                    json!({ "input": input }),
                )
                .await;
            body["candidates"][0].clone()
        }
    };
    let first = lookup(handle).await;
    assert_eq!(first["kind"], "youtube", "{first}");
    assert_eq!(first["subscribed_channel_id"], Value::Null);
    // Subscribing resolves the handle to a channel id (network), and keeps
    // the handle's keys next to it: stored here the way subscribe_spec does.
    let config = json!({"target": {"type": "channel", "id": "UCHnyfMqiRRG1u-2MsSQLbXA"}});
    let channel =
        c.t.store
            .create_typed_channel(
                1,
                "https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA#youtube:target.id=UCHnyfMqiRRG1u-2MsSQLbXA&target.type=channel",
                Some("Veritasium"),
                None,
                "youtube",
                Some(&config.to_string()),
            )
            .await
            .unwrap();
    let asked: sluice_channels::ChannelSpec =
        serde_json::from_value(first["spec"].clone()).unwrap();
    c.t.store
        .add_lookup_keys(channel.id, &sluice_channels::lookup_keys(&asked.config))
        .await
        .unwrap();
    for input in [handle, "youtube.com/@Veritasium"] {
        assert_eq!(
            lookup(input).await["subscribed_channel_id"],
            channel.id,
            "{input}"
        );
    }
    // and by its channel id, as before
    let by_id = lookup("https://www.youtube.com/channel/UCHnyfMqiRRG1u-2MsSQLbXA").await;
    assert_eq!(by_id["subscribed_channel_id"], channel.id);
    assert_eq!(
        lookup("https://www.youtube.com/@other").await["subscribed_channel_id"],
        Value::Null
    );
}

#[tokio::test]
async fn subscribe_with_an_rss_spec_and_weight() {
    let c = Ctx::new().await;
    let (_, feed) = c
        .call(Method::POST, "/api/v1/feeds", json!({"title": "Morning"}))
        .await;
    let feed_url = feed_server().await;
    // The fetch_url a client sends is ignored: the config's url is fetched.
    let spec = json!({"config": {"kind": "rss", "config": {"url": feed_url}},
                      "fetch_url": "http://127.0.0.1:9/elsewhere.xml"});
    let (status, body) = c
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"spec": spec, "feed_ids": [feed["id"]], "weight": 2.5}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["channel_type"], "rss");
    assert_eq!(body["unread_count"], 3);
    assert_eq!(body["url"], feed_url);
    let (_, members) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{}/channels", feed["id"]),
            Value::Null,
        )
        .await;
    assert_eq!(members["channels"][0]["weight"], 2.5);

    let (status, _) = c
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"url": feed_url, "input": "hn"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = c
        .call(Method::POST, "/api/v1/channels", json!({"spec": spec}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

const ARTICLE_WORDS: &str = "Hand tools reward patience. A sharp chisel, a steady saw and a marking gauge are all a beginner needs to cut a tight joint. ";

/// A site without a feed: a listing page linking to two articles.
async fn website_server() -> String {
    let listing = r#"<!doctype html><html><head><title>Sawdust Gazette</title></head><body>
<div id="masthead"><a href="/">Home</a> <a href="/about">About</a></div>
<div class="story-list">
  <div class="story"><h3 class="headline"><a href="/news/2026-12-21-dovetails-by-hand">Cutting dovetails by hand</a></h3></div>
  <div class="story"><h3 class="headline"><a href="/news/2026-12-20-sharpening-chisels">Sharpening chisels in ten minutes</a></h3></div>
</div></body></html>"#;
    let article = move || async move {
        let body = ARTICLE_WORDS.repeat(30);
        (
            [(header::CONTENT_TYPE, "text/html")],
            format!(
                "<!doctype html><html><head><title>Article</title></head><body>\
                 <nav><a href=\"/\">Home</a></nav><article><h1>Article</h1>\
                 <p>{body}</p><p>{body}</p></article></body></html>"
            ),
        )
    };
    let app = Router::new()
        .route(
            "/",
            get(move || async move { ([(header::CONTENT_TYPE, "text/html")], listing) }),
        )
        .route("/news/{slug}", get(article));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/")
}

#[tokio::test]
async fn website_channels_get_full_text() {
    let c = Ctx::new().await;
    let site = website_server().await;
    let (status, preview) = c
        .call(
            Method::POST,
            "/api/v1/channels/preview",
            json!({"input": site}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["kind"], "website");
    assert_eq!(preview["posts"].as_array().unwrap().len(), 2, "{preview}");
    assert!(
        preview["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("no feed")),
        "{preview}"
    );

    let (status, channel) = c
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"spec": preview["spec"]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{channel}");
    assert_eq!(channel["channel_type"], "website");
    let (_, list) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", channel["id"]),
            Value::Null,
        )
        .await;
    let entries = list["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{list}");
    for e in entries {
        assert_eq!(e["full_text"], true, "{e}");
        assert!(e["content"].as_str().unwrap().contains("sharp chisel"));
    }
}

#[tokio::test]
async fn integrations_store_only_whether_a_reddit_client_id_is_set() {
    let c = Ctx::new().await;
    let (status, body) = c
        .call(Method::GET, "/api/v1/integrations", Value::Null)
        .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::OK,
            json!({"reddit_client_id_set": false, "nasa_api_key_set": false})
        )
    );
    let (status, body) = c
        .call(
            Method::PUT,
            "/api/v1/integrations",
            json!({"reddit_client_id": "AbC-123_xyzQ"}),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::OK,
            json!({"reddit_client_id_set": true, "nasa_api_key_set": false})
        )
    );
    assert_eq!(
        c.t.store
            .integration(1, sluice_store::REDDIT_CLIENT_ID)
            .await
            .unwrap()
            .as_deref(),
        Some("AbC-123_xyzQ")
    );
    let (status, _) = c
        .call(
            Method::PUT,
            "/api/v1/integrations",
            json!({"reddit_client_id": "no spaces allowed"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, body) = c
        .call(
            Method::PUT,
            "/api/v1/integrations",
            json!({"reddit_client_id": null}),
        )
        .await;
    assert_eq!(
        body,
        json!({"reddit_client_id_set": false, "nasa_api_key_set": false})
    );
}

/// A Feed with a busy channel (one post an hour with varying engagement)
/// and a quiet one (one post a day), over the last `days` days.
async fn busy_and_quiet(c: &Ctx, days: i64) -> (i64, i64, i64) {
    let (_, feed) = c
        .call(Method::POST, "/api/v1/feeds", json!({"title": "Mix"}))
        .await;
    let feed_id = feed["id"].as_i64().unwrap();
    let busy = c.hn_channel(1).await;
    let quiet =
        c.t.store
            .create_channel(1, "https://quiet.example/feed.xml", Some("Quiet"), None)
            .await
            .unwrap();
    let now = chrono::Utc::now();
    let at = |hours: i64| sluice_core::time::format(now - chrono::Duration::hours(hours));
    let busy_entries: Vec<NewEntry> = (1..days * 24)
        .map(|h| NewEntry {
            guid: format!("b{h}"),
            url: format!("https://busy.example/{h}"),
            title: format!("Busy {h}"),
            content: "x".into(),
            published_at: Some(at(h)),
            engagement: Some(((h * 37) % 500) as f64),
            ..NewEntry::default()
        })
        .collect();
    let quiet_entries: Vec<NewEntry> = (0..days)
        .map(|d| NewEntry {
            guid: format!("q{d}"),
            url: format!("https://quiet.example/{d}"),
            title: format!("Quiet {d}"),
            content: "x".into(),
            published_at: Some(at(d * 24 + 5)),
            ..NewEntry::default()
        })
        .collect();
    c.t.store
        .upsert_entries(1, busy.id, &busy_entries)
        .await
        .unwrap();
    c.t.store
        .upsert_entries(1, quiet.id, &quiet_entries)
        .await
        .unwrap();
    for id in [busy.id, quiet.id] {
        c.t.store.add_to_feed(1, feed_id, id).await.unwrap();
    }
    (feed_id, busy.id, quiet.id)
}

async fn read_stream(c: &Ctx, feed_id: i64, limit: usize) -> (Vec<i64>, usize) {
    let mut ids = Vec::new();
    let mut skipped = 0;
    let mut cursor: Option<String> = None;
    loop {
        let uri = match &cursor {
            Some(cur) => format!("/api/v1/feeds/{feed_id}/stream?limit={limit}&cursor={cur}"),
            None => format!("/api/v1/feeds/{feed_id}/stream?limit={limit}"),
        };
        let (status, page) = c.call(Method::GET, &uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        ids.extend(
            page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_i64().unwrap()),
        );
        skipped += page["skipped"].as_u64().unwrap() as usize;
        if page["done"] == true {
            assert_eq!(page["cursor"], Value::Null);
            return (ids, skipped);
        }
        cursor = Some(page["cursor"].as_str().unwrap().to_owned());
    }
}

#[tokio::test]
async fn feed_stream_pages_concatenate_and_cursors_expire_on_changes() {
    let c = Ctx::new().await;
    let (feed_id, busy, quiet) = busy_and_quiet(&c, 5).await;
    for overflow in [true, false] {
        c.call(
            Method::PATCH,
            &format!("/api/v1/feeds/{feed_id}"),
            json!({"order": "diverse", "allow_quantity_overflow": overflow}),
        )
        .await;
        let (whole, skipped_whole) = read_stream(&c, feed_id, 200).await;
        for limit in [1, 7, 50] {
            let (paged, skipped) = read_stream(&c, feed_id, limit).await;
            assert_eq!(paged, whole, "overflow {overflow}, limit {limit}");
            assert_eq!(skipped, skipped_whole);
        }
        if overflow {
            assert_eq!(whole.len(), 5 * 24 - 1 + 5);
            assert_eq!(skipped_whole, 0);
        } else {
            // The busy channel is trimmed to about its share.
            assert!(skipped_whole > 50, "{skipped_whole}");
        }
    }

    // Read entries stay in the stream, marked read.
    let (_, page) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/stream?limit=3"),
            Value::Null,
        )
        .await;
    let first = page["entries"][0]["id"].as_i64().unwrap();
    c.call(
        Method::POST,
        "/api/v1/entries/state",
        json!({"ids": [first], "status": "read"}),
    )
    .await;
    let (_, again) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/stream?limit=3"),
            Value::Null,
        )
        .await;
    assert_eq!(again["entries"][0]["id"], first);
    assert_eq!(again["entries"][0]["status"], "read");
    assert!(
        again["entries"][0]["channel_id"] == busy || again["entries"][0]["channel_id"] == quiet
    );

    // A weight change invalidates cursors.
    let cursor = again["cursor"].as_str().unwrap().to_owned();
    c.call(
        Method::PUT,
        &format!("/api/v1/feeds/{feed_id}/channels/{quiet}"),
        json!({"weight": 3}),
    )
    .await;
    let (status, body) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/stream?cursor={cursor}"),
            Value::Null,
        )
        .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::CONFLICT,
            json!({"error": "feed changed", "reset": true})
        )
    );
    let (status, _) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/stream?cursor=garbage"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A cursor from an earlier composer version restarts too.
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let mut old = b64.decode(&cursor).unwrap();
    old[0] = 1;
    let (status, body) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/stream?cursor={}", b64.encode(old)),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reset"], true);

    // An empty Feed.
    let (_, empty) = c
        .call(Method::POST, "/api/v1/feeds", json!({"title": "Empty"}))
        .await;
    let (_, page) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{}/stream", empty["id"]),
            Value::Null,
        )
        .await;
    assert_eq!(
        page,
        json!({"entries": [], "skipped": 0, "cursor": null, "done": true, "cards": []})
    );
}

#[tokio::test]
async fn feed_preview_shares_follow_weights() {
    let c = Ctx::new().await;
    let (feed_id, busy, quiet) = busy_and_quiet(&c, 10).await;
    let uri = format!("/api/v1/feeds/{feed_id}/preview");
    let share = |body: &Value, id: i64| {
        body["per_channel"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["channel_id"] == id)
            .unwrap()
            .clone()
    };
    let (status, even) = c
        .call(
            Method::POST,
            &uri,
            json!({"allow_quantity_overflow": false, "weights": {busy.to_string(): 1, quiet.to_string(): 1}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{even}");
    let (_, favour_quiet) = c
        .call(
            Method::POST,
            &uri,
            json!({"allow_quantity_overflow": false, "weights": {busy.to_string(): 1, quiet.to_string(): 4}}),
        )
        .await;
    let q_even = share(&even, quiet)["share"].as_f64().unwrap();
    let q_more = share(&favour_quiet, quiet)["share"].as_f64().unwrap();
    assert!(q_more > q_even, "{q_even} -> {q_more}");
    assert_eq!(share(&favour_quiet, quiet)["weight"], 4.0);
    // The busy channel posts ~24 a day; the composed Feed shows far fewer.
    let b = share(&even, busy);
    assert!(b["posts_per_day_raw"].as_f64().unwrap() > 15.0, "{b}");
    assert!(
        b["posts_per_day_composed"].as_f64().unwrap() < b["posts_per_day_raw"].as_f64().unwrap()
    );
    assert!(even["entries"].as_array().unwrap().len() <= 30);
    assert!(even["entries"][0]["title"].is_string());
    // With overflow allowed everything of the last week is shown.
    let (_, all) = c
        .call(Method::POST, &uri, json!({"allow_quantity_overflow": true}))
        .await;
    let total = all["total_per_day"].as_f64().unwrap();
    assert!(total > 23.0, "{all}");

    let (status, _) = c
        .call(Method::POST, &uri, json!({"weights": {"999": 1}}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = c
        .call(
            Method::POST,
            &uri,
            json!({"weights": {busy.to_string(): 0}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// Regression: a channel added a day ago (so with a day of posts) next to a
/// blog with a week of back catalogue. The blog used to be alone, hence
/// untrimmed, over the six older days and took most of the preview.
#[tokio::test]
async fn feed_preview_measures_new_channels_over_their_coverage() {
    let c = Ctx::new().await;
    let (_, feed) = c
        .call(
            Method::POST,
            "/api/v1/feeds",
            json!({"title": "New", "allow_quantity_overflow": false}),
        )
        .await;
    let feed_id = feed["id"].as_i64().unwrap();
    let busy = c.hn_channel(1).await;
    let blog =
        c.t.store
            .create_channel(1, "https://blog.example/feed.xml", Some("Blog"), None)
            .await
            .unwrap();
    let now = chrono::Utc::now();
    let at = |minutes: i64| sluice_core::time::format(now - chrono::Duration::minutes(minutes));
    let entries = |prefix: &str, every: i64, span: i64| -> Vec<NewEntry> {
        (1..span / every)
            .map(|i| NewEntry {
                guid: format!("{prefix}{i}"),
                url: format!("https://{prefix}.example/{i}"),
                title: format!("{prefix} {i}"),
                content: "x".into(),
                published_at: Some(at(i * every)),
                engagement: Some(((i * 37) % 500) as f64),
                ..NewEntry::default()
            })
            .collect()
    };
    // 40 a day for the last day; 3 a day for the last week
    c.t.store
        .upsert_entries(1, busy.id, &entries("hn", 36, 24 * 60))
        .await
        .unwrap();
    c.t.store
        .upsert_entries(1, blog.id, &entries("blog", 8 * 60, 7 * 24 * 60))
        .await
        .unwrap();
    for id in [busy.id, blog.id] {
        c.t.store.add_to_feed(1, feed_id, id).await.unwrap();
    }
    let (status, body) = c
        .call(
            Method::POST,
            &format!("/api/v1/feeds/{feed_id}/preview"),
            json!({"allow_quantity_overflow": false}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let get = |id: i64| {
        body["per_channel"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["channel_id"] == id)
            .unwrap()
            .clone()
    };
    let (b, l) = (get(busy.id), get(blog.id));
    let f = |v: &Value, k: &str| v[k].as_f64().unwrap();
    assert!((0.35..=0.65).contains(&f(&b, "share")), "{body}");
    assert!((0.9..=1.1).contains(&f(&b, "covered_days")), "{body}");
    assert!((6.5..=7.0).contains(&f(&l, "covered_days")), "{body}");
    assert!((0.9..=1.1).contains(&f(&body, "window_days")), "{body}");
    // rates over each channel's coverage, with the same window: composed
    // never exceeds raw
    assert!(
        (35.0..=45.0).contains(&f(&b, "posts_per_day_raw")),
        "{body}"
    );
    assert!((2.5..=3.5).contains(&f(&l, "posts_per_day_raw")), "{body}");
    for v in [&b, &l] {
        assert!(f(v, "posts_per_day_composed") <= f(v, "posts_per_day_raw") + 1e-9);
        assert!(f(v, "posts_per_day_composed") > 1.5, "{body}");
    }

    // The stream itself: the blog's older posts are trimmed to the pace too.
    let (ids, skipped) = read_stream(&c, feed_id, 50).await;
    assert!(skipped > 20, "{skipped}");
    assert!(ids.len() < 25, "{}", ids.len());
}

/// Timing of the stream and the Feed preview on ~5 000 entries
/// (`cargo test --release -p sluice-api perf_ -- --ignored --nocapture`).
#[tokio::test]
#[ignore = "timing, run by hand"]
async fn perf_stream_and_preview() {
    let c = Ctx::new().await;
    let (_, feed) = c
        .call(Method::POST, "/api/v1/feeds", json!({"title": "Big"}))
        .await;
    let feed_id = feed["id"].as_i64().unwrap();
    let now = chrono::Utc::now();
    // Five channels: 2/h, 1/h, 8/day, 2/day, 1 every 3 days, over 60 days.
    let rates_per_day = [48, 24, 8, 2];
    let mut total = 0;
    for (i, per_day) in rates_per_day.iter().chain(&[1]).enumerate() {
        let channel =
            c.t.store
                .create_channel(1, &format!("https://c{i}.example/feed"), None, None)
                .await
                .unwrap();
        let step = 86_400 / per_day;
        let n = if i == 4 { 20 } else { 60 * per_day };
        let entries: Vec<NewEntry> = (0..n)
            .map(|k| NewEntry {
                guid: format!("{i}-{k}"),
                url: format!("https://c{i}.example/{k}"),
                title: format!("Post {k}"),
                content: "<p>text</p>".into(),
                published_at: Some(sluice_core::time::format(
                    now - chrono::Duration::seconds(k * step * if i == 4 { 3 } else { 1 } + 60),
                )),
                engagement: Some(((k * 7919) % 1000) as f64),
                ..NewEntry::default()
            })
            .collect();
        total += entries.len();
        c.t.store
            .upsert_entries(1, channel.id, &entries)
            .await
            .unwrap();
        c.t.store.add_to_feed(1, feed_id, channel.id).await.unwrap();
    }
    for overflow in [true, false] {
        c.call(
            Method::PATCH,
            &format!("/api/v1/feeds/{feed_id}"),
            json!({"order": "diverse", "allow_quantity_overflow": overflow}),
        )
        .await;
        let start = std::time::Instant::now();
        let (_, page) = c
            .call(
                Method::GET,
                &format!("/api/v1/feeds/{feed_id}/stream?limit=50"),
                Value::Null,
            )
            .await;
        let first = start.elapsed();
        let cursor = page["cursor"].as_str().unwrap().to_owned();
        let start = std::time::Instant::now();
        let (status, _) = c
            .call(
                Method::GET,
                &format!("/api/v1/feeds/{feed_id}/stream?limit=50&cursor={cursor}"),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let second = start.elapsed();
        let start = std::time::Instant::now();
        let (status, _) = c
            .call(
                Method::POST,
                &format!("/api/v1/feeds/{feed_id}/preview"),
                json!({"allow_quantity_overflow": overflow}),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let preview = start.elapsed();
        println!(
            "{total} entries, overflow {overflow}: stream page 1 {first:?}, page 2 {second:?}, preview {preview:?}"
        );
    }
}

/// Reddit is set aside: lookups explain it (with Lemmy suggestions),
/// previews and subscriptions are refused, existing channels stay but are
/// never polled.
#[tokio::test]
async fn reddit_is_set_aside() {
    let c = Ctx::new().await;
    // The lookup leaves Reddit out of the candidates and says why. (It also
    // searches Lemmy for the name; offline that finds nothing, which is fine.)
    let (status, body) = c
        .call(
            Method::POST,
            "/api/v1/channels/lookup",
            json!({"input": "r/woodworking top 500"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let notice = body["notice"].as_str().unwrap();
    assert!(
        notice.starts_with("Reddit closed its feeds and public API in late 2026"),
        "{notice}"
    );
    assert!(notice.contains("Try Lemmy: !woodworking@"), "{notice}");
    let kinds: Vec<&str> = body["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["lemmy"]);
    assert!(
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["kind"] == "lemmy")
    );

    // Preview and subscribe: 422 with the same kind of message, whether
    // asked by spec or by input (which must not fall through to the guess).
    let spec = json!({"config": {"kind": "reddit", "config": {"target": {"type": "subreddit", "name": "rust"}, "sort": "hot"}}});
    for (uri, body) in [
        ("/api/v1/channels/preview", json!({"spec": spec})),
        ("/api/v1/channels/preview", json!({"input": "r/rust"})),
        ("/api/v1/channels", json!({"spec": spec})),
        ("/api/v1/channels", json!({"input": "r/rust"})),
        (
            "/api/v1/channels",
            json!({"input": "https://www.reddit.com/user/spez"}),
        ),
    ] {
        let (status, answer) = c.call(Method::POST, uri, body.clone()).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{uri} {body}: {answer}"
        );
        assert!(
            answer["error"]
                .as_str()
                .unwrap()
                .starts_with("Reddit closed its feeds"),
            "{answer}"
        );
    }
    assert!(
        c.t.store
            .channels(c.user_id())
            .await
            .unwrap()
            .iter()
            .all(|ch| ch.channel_type != "reddit")
    );

    // A Reddit channel from before: kept, explained, never due, not refreshed.
    let channel = c
        .t
        .store
        .create_typed_channel(
            c.user_id(),
            "https://www.reddit.com/r/rust/#reddit:sort=hot&target.name=rust&target.type=subreddit",
            Some("r/rust"),
            Some("https://www.reddit.com/r/rust/"),
            "reddit",
            Some(r#"{"target": {"type": "subreddit", "name": "rust"}, "sort": "hot"}"#),
        )
        .await
        .unwrap();
    assert!(!channel.is_polled());
    let due = c.t.store.due_channels(100).await.unwrap();
    assert!(due.iter().all(|d| d.id != channel.id));
    let (_, json) = c
        .call(
            Method::GET,
            &format!("/api/v1/channels/{}", channel.id),
            json!(null),
        )
        .await;
    assert_eq!(json["channel_type"], "reddit");
    assert_eq!(json["brand"], "reddit");
    assert!(
        json["unsupported"]
            .as_str()
            .unwrap()
            .starts_with("Reddit closed its feeds in November 2026")
    );
    let (_, refreshed) = c
        .call(
            Method::POST,
            &format!("/api/v1/channels/{}/refresh", channel.id),
            json!(null),
        )
        .await;
    assert_eq!(refreshed["result"], "failed", "{refreshed}");
    let (status, _) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{}", channel.id),
            json!({"config": {"min_score": 100}}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    // Other channels say nothing.
    let hn = c.hn_channel(100).await;
    let (_, json) = c
        .call(
            Method::GET,
            &format!("/api/v1/channels/{}", hn.id),
            json!(null),
        )
        .await;
    assert_eq!(json["unsupported"], Value::Null);
    // Unsubscribing works as for any channel.
    let (status, _) = c
        .call(
            Method::DELETE,
            &format!("/api/v1/channels/{}", channel.id),
            json!(null),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// Lemmy posts keep their titles (not social posts) and their author, and
/// a later poll refreshes their score.
#[tokio::test]
async fn lemmy_posts_are_titled_posts_with_authors() {
    let c = Ctx::new().await;
    let config = json!({"instance": "lemmy.ca", "target": {"type": "community", "name": "woodworking"}, "min_score": 20});
    let channel = c
        .t
        .store
        .create_typed_channel(
            c.user_id(),
            "https://lemmy.ca/c/woodworking#lemmy:instance=lemmy.ca&min_score=20&target.name=woodworking&target.type=community",
            Some("Woodworking on lemmy.ca (20+ points)"),
            Some("https://lemmy.ca/c/woodworking"),
            "lemmy",
            Some(&config.to_string()),
        )
        .await
        .unwrap();
    let make = |score: f64, comments: u64| -> FetchedPost {
        serde_json::from_value(json!({
            "guid": "https://lemmy.world/post/1",
            "url": "https://blog.example.com/workbench",
            "title": "My new workbench",
            "author": "Thenewred",
            "author_handle": "@thenewred@lemmy.world",
            "author_avatar": "https://lemmy.world/pictrs/image/a.webp",
            "content_html": format!("<p><a href=\"https://blog.example.com/workbench\">https://blog.example.com/workbench</a></p><p><a href=\"https://lemmy.ca/post/9\">{score} points, 3 comments</a></p>"),
            "published": "2026-12-21T10:00:00Z",
            "engagement": score,
            "score": score.ln_1p(),
            "comments": comments,
            "comments_url": "https://lemmy.ca/post/9",
            "enclosures": [],
            "image": null,
        }))
        .unwrap()
    };
    let stored =
        c.t.engine
            .ingest_typed(&channel, &[make(25.0, 3)], false)
            .await
            .unwrap();
    assert_eq!(stored.inserted, 1);
    let (_, list) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", channel.id),
            json!(null),
        )
        .await;
    let e = &list["entries"][0];
    assert_eq!(e["title"], "My new workbench");
    assert_eq!(e["is_social"], false);
    assert_eq!(e["author_handle"], "@thenewred@lemmy.world");
    assert_eq!(e["comments_url"], "https://lemmy.ca/post/9");
    assert_eq!(e["engagement"], 25.0);
    assert_eq!(e["comment_count"], 3);
    // Only a link and the score: thin, so the article gets fetched.
    assert_eq!(e["thin"], true, "{e}");

    c.t.engine
        .ingest_typed(&channel, &[make(80.0, 12)], false)
        .await
        .unwrap();
    let (_, list) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", channel.id),
            json!(null),
        )
        .await;
    assert_eq!(list["total"], 1);
    assert_eq!(list["entries"][0]["engagement"], 80.0);
    assert_eq!(list["entries"][0]["comment_count"], 12);

    let (_, json) = c
        .call(
            Method::GET,
            &format!("/api/v1/channels/{}", channel.id),
            json!(null),
        )
        .await;
    assert_eq!(json["brand"], "lemmy");
    assert_eq!(json["is_social"], false);
    assert_eq!(json["config"]["min_score"], 20);
    // The threshold moves the auto title along.
    let (status, json) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{}", channel.id),
            json!({"config": {"min_score": 50, "sort": "top_week", "include_nsfw": true}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["title"], "Woodworking on lemmy.ca (50+ points)");
    assert_eq!(json["config"]["sort"], "top_week");
    assert_eq!(json["config"]["include_nsfw"], true);
    let (status, _) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{}", channel.id),
            json!({"config": {"sort": "sideways"}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
