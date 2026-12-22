//! Newsletters by email: the inbound endpoint, its secret, channels created
//! from senders, notices, and dedup with a feed of the same posts.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, StatusCode, header};
use axum::routing::get;
use serde_json::{Value, json};

use crate::tests::TestApp;

const SUBSTACK: &[u8] =
    include_bytes!("../../sluice-sources/tests/fixtures/newsletters/substack_paid.eml");
const BUTTONDOWN: &[u8] =
    include_bytes!("../../sluice-sources/tests/fixtures/newsletters/buttondown_plain.eml");
const CONFIRMATION: &[u8] =
    include_bytes!("../../sluice-sources/tests/fixtures/newsletters/confirmation.eml");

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

    async fn secret(&self) -> String {
        let (status, body) = self
            .call(Method::POST, "/api/v1/newsletters/secret", Value::Null)
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let secret = body["secret"].as_str().unwrap().to_owned();
        assert!(secret.starts_with("sli_"));
        secret
    }

    async fn deliver(&self, secret: Option<&str>, raw: impl Into<Body>) -> (StatusCode, Value) {
        let auth = secret.map(|s| format!("Bearer {s}"));
        let mut headers = vec![
            ("content-type", "message/rfc822"),
            ("x-sluice-recipient", "news+kyle@example.org"),
        ];
        if let Some(auth) = &auth {
            headers.push(("authorization", auth.as_str()));
        }
        self.t
            .send(Method::POST, "/api/v1/inbound/email", &headers, raw.into())
            .await
    }

    async fn entries(&self, query: &str) -> Vec<Value> {
        let (status, list) = self
            .call(
                Method::GET,
                &format!("/api/v1/entries?{query}&order=id&direction=asc"),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{list}");
        list["entries"].as_array().unwrap().clone()
    }
}

#[tokio::test]
async fn secrets_are_required_and_checked() {
    let c = Ctx::new().await;
    let (status, overview) = c
        .call(Method::GET, "/api/v1/newsletters", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overview["configured"], false);
    assert_eq!(overview["address_hint"], "news+kyle@your-domain");

    // No secret, a wrong one, an API token: all 401.
    assert_eq!(c.deliver(None, SUBSTACK).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        c.deliver(Some("sli_wrong"), SUBSTACK).await.0,
        StatusCode::UNAUTHORIZED
    );
    let token = c.bearer.trim_start_matches("Bearer ").to_owned();
    assert_eq!(
        c.deliver(Some(&token), SUBSTACK).await.0,
        StatusCode::UNAUTHORIZED
    );

    let first = c.secret().await;
    // Rotating replaces the secret: the old one stops working.
    let secret = c.secret().await;
    assert_ne!(first, secret);
    assert_eq!(
        c.deliver(Some(&first), SUBSTACK).await.0,
        StatusCode::UNAUTHORIZED
    );
    // The secret isn't an API token either.
    let (status, _) =
        c.t.json(
            Method::GET,
            "/api/v1/me",
            &[("authorization", &format!("Bearer {secret}"))],
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Too big: 413, before anything is stored.
    let big = vec![b'a'; crate::newsletters::MAX_EMAIL_BYTES + 1];
    assert_eq!(
        c.deliver(Some(&secret), big).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    // Empty: 400; not a message: 422.
    assert_eq!(
        c.deliver(Some(&secret), "").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        c.deliver(Some(&secret), "just some words").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let (status, overview) = c
        .call(Method::GET, "/api/v1/newsletters", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overview["configured"], true);
    assert_eq!(overview["channels"], json!([]));
}

#[tokio::test]
async fn repeated_failures_are_rate_limited() {
    let c = Ctx::new().await;
    let secret = c.secret().await;
    for _ in 0..10 {
        assert_eq!(
            c.deliver(Some("sli_nope"), SUBSTACK).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    // Blocked now, even with the right secret, for a while.
    assert_eq!(
        c.deliver(Some(&secret), SUBSTACK).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn first_email_creates_the_channel_and_repeats_are_ignored() {
    let c = Ctx::new().await;
    let secret = c.secret().await;
    let (status, body) = c.deliver(Some(&secret), SUBSTACK).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "stored");
    assert_eq!(body["new_channel"], true);
    let channel_id = body["channel_id"].as_i64().unwrap();
    let entry_id = body["entry_id"].as_i64().unwrap();

    let (_, channel) = c
        .call(
            Method::GET,
            &format!("/api/v1/channels/{channel_id}"),
            Value::Null,
        )
        .await;
    assert_eq!(channel["channel_type"], "newsletter");
    assert_eq!(channel["title"], "Platformer");
    assert_eq!(channel["url"], "sluice:newsletter/platformer.substack.com");
    assert_eq!(channel["site_url"], "https://platformer.substack.com/");
    assert_eq!(channel["kind"], "regular");
    // In the user's first Feed (there's no "Newsletters" Feed).
    assert_eq!(channel["feed_ids"].as_array().unwrap().len(), 1);

    let (_, entry) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries/{entry_id}"),
            Value::Null,
        )
        .await;
    assert_eq!(entry["title"], "The week in platforms");
    assert_eq!(
        entry["url"],
        "https://platformer.substack.com/p/the-week-in-platforms"
    );
    assert_eq!(entry["author"], "Casey Newton from Platformer");
    assert_eq!(entry["published_at"], "2026-12-21T14:00:00.000Z");
    assert_eq!(entry["status"], "unread");
    let content = entry["content"].as_str().unwrap();
    assert!(content.contains("Behind the paywall"), "{content}");
    assert!(!content.contains("eotrx"), "{content}");

    // The same message again (a retry): one entry.
    let (status, body) = c.deliver(Some(&secret), SUBSTACK).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "duplicate");
    assert_eq!(body["entry_id"], entry_id);
    assert_eq!(
        c.entries(&format!("channel_id={channel_id}")).await.len(),
        1
    );

    // Another sender, another channel; no web version needed.
    let (status, body) = c.deliver(Some(&secret), BUTTONDOWN).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_ne!(body["channel_id"], channel_id);

    // The channel is never polled, and its address can't change.
    let channel = c.t.store.channel(1, channel_id).await.unwrap();
    assert!(!channel.is_polled());
    let (status, _) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{channel_id}"),
            json!({"url": "https://example.com/feed"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{channel_id}"),
            json!({"title": "Platformer (paid)"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (_, overview) = c
        .call(Method::GET, "/api/v1/newsletters", Value::Null)
        .await;
    let titles: Vec<&str> = overview["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Jane's Notes", "Platformer (paid)"]);
    assert_eq!(overview["address_hint"], "news+kyle@example.org");
    assert!(overview["last_received_at"].is_string());
}

#[tokio::test]
async fn new_senders_go_to_a_newsletters_feed() {
    let c = Ctx::new().await;
    let (status, feed) = c
        .call(
            Method::POST,
            "/api/v1/feeds",
            json!({"title": "Newsletters"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{feed}");
    let secret = c.secret().await;
    let (_, body) = c.deliver(Some(&secret), SUBSTACK).await;
    let (_, channel) = c
        .call(
            Method::GET,
            &format!("/api/v1/channels/{}", body["channel_id"]),
            Value::Null,
        )
        .await;
    assert_eq!(channel["feed_ids"], json!([feed["id"]]));
}

#[tokio::test]
async fn confirmation_mails_become_notices() {
    let c = Ctx::new().await;
    let secret = c.secret().await;
    let (status, body) = c.deliver(Some(&secret), CONFIRMATION).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "notice");
    let id = body["notice_id"].as_i64().unwrap();
    // Not a post: no channel, no entry.
    assert!(c.entries("status=unread").await.is_empty());

    let (_, overview) = c
        .call(Method::GET, "/api/v1/newsletters", Value::Null)
        .await;
    assert_eq!(overview["channels"], json!([]));
    let notices = overview["recent_notices"].as_array().unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["kind"], "confirmation");
    assert_eq!(
        notices[0]["subject"],
        "Confirm your subscription to Jane's Notes"
    );
    assert!(notices[0].get("content").is_none());

    let (status, notice) = c
        .call(
            Method::GET,
            &format!("/api/v1/newsletters/notices/{id}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        notice["content"]
            .as_str()
            .unwrap()
            .contains("https://buttondown.com/jane/confirm/0123-4567")
    );
    // Delivered twice: still one.
    assert_eq!(
        c.deliver(Some(&secret), CONFIRMATION).await.1["notice_id"],
        Value::Null
    );
    let (status, _) = c
        .call(
            Method::DELETE,
            &format!("/api/v1/newsletters/notices/{id}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// A feed carrying the teaser of the same post the email has in full.
async fn teaser_feed() -> String {
    const RSS: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel>
<title>Platformer</title><link>https://platformer.substack.com/</link>
<item><title>The week in platforms</title>
  <link>https://platformer.substack.com/p/the-week-in-platforms</link>
  <guid>https://platformer.substack.com/p/the-week-in-platforms</guid>
  <pubDate>Mon, 21 Dec 2026 14:00:00 GMT</pubDate>
  <description>Paid subscribers get the whole thing.</description></item>
</channel></rss>"#;
    let app = Router::new().route(
        "/feed",
        get(|| async { ([(header::CONTENT_TYPE, "application/rss+xml")], RSS) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/feed")
}

#[tokio::test]
async fn the_email_replaces_the_feeds_teaser() {
    let c = Ctx::new().await;
    let (status, rss) = c
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"url": teaser_feed().await}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{rss}");
    let rss_entries = c.entries(&format!("channel_id={}", rss["id"])).await;
    assert_eq!(rss_entries.len(), 1);
    let teaser_id = rss_entries[0]["id"].as_i64().unwrap();

    let secret = c.secret().await;
    let (status, body) = c.deliver(Some(&secret), SUBSTACK).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let email_id = body["entry_id"].as_i64().unwrap();

    // One copy left in the lists: the email's.
    let unread = c.entries("status=unread").await;
    let ids: Vec<i64> = unread.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, [email_id]);
    let teaser = c.t.store.entry(1, teaser_id).await.unwrap();
    assert_eq!(teaser.status, "removed");
    assert_eq!(teaser.duplicate_of, Some(email_id));
}

#[tokio::test]
async fn a_feed_item_after_the_email_is_the_duplicate() {
    let c = Ctx::new().await;
    let secret = c.secret().await;
    let (_, body) = c.deliver(Some(&secret), SUBSTACK).await;
    let email_id = body["entry_id"].as_i64().unwrap();
    let (status, rss) = c
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"url": teaser_feed().await}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{rss}");
    let ids: Vec<i64> = c
        .entries("status=unread")
        .await
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [email_id]);
}
