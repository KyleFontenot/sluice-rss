//! Event channels: the webhook endpoint (tokens, limits, payloads), a
//! watched page and a price tracker against a local server, recognising
//! input, and config changes.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, StatusCode, header};
use axum::routing::get;
use serde_json::{Value, json};

use crate::tests::TestApp;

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
        let (_, listed) = self
            .call(
                Method::GET,
                &format!("/api/v1/entries?channel_id={channel_id}&order=id&direction=asc"),
                Value::Null,
            )
            .await;
        listed["entries"].as_array().cloned().unwrap_or_default()
    }

    async fn hook(&self, path: &str, content_type: &str, body: &str) -> (StatusCode, Value) {
        self.t
            .send(
                Method::POST,
                path,
                &[("content-type", content_type)],
                Body::from(body.to_owned()),
            )
            .await
    }
}

/// Serves `page` (which a test can change) at `/page` on a random port.
async fn page_server(page: Arc<Mutex<String>>) -> String {
    let app = Router::new().route(
        "/page",
        get(move || {
            let body = page.lock().unwrap().clone();
            async move { ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/page")
}

#[tokio::test]
async fn webhook_tokens_limits_and_payloads() {
    let c = Ctx::new().await;
    let (status, ch) = c
        .call(
            Method::POST,
            "/api/v1/events",
            json!({"type": "webhook", "config": {"max_per_hour": 3}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ch}");
    let id = ch["id"].as_i64().unwrap();
    let path = ch["webhook"]["path"].as_str().unwrap().to_owned();
    let token = ch["webhook"]["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("slh_") && token.len() > 40);
    assert_eq!(ch["channel_type"], "webhook");
    assert_eq!(ch["config"]["token_set"], true);

    // The token is never shown again.
    let (_, got) = c
        .call(Method::GET, &format!("/api/v1/channels/{id}"), Value::Null)
        .await;
    assert!(!got.to_string().contains(&token));
    let secret = c.t.store.channel_secret(id).await.unwrap().unwrap();
    assert!(secret.starts_with("sha256:") && !secret.contains(&token));

    let (status, body) = c.hook(&path, "application/json", r#"{"title":"Backup done","message":"Took **4** minutes","priority":4,"tags":["backup"]}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let entries = c.entries(id).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["title"], "Backup done");
    assert_eq!(entries[0]["card"]["type"], "webhook");
    assert_eq!(entries[0]["card"]["data"]["priority"], 4);

    // A wrong token, or another channel's id, is a plain 404.
    let wrong = format!("/api/v1/hooks/{id}/slh_{}", "A".repeat(43));
    assert_eq!(
        c.hook(&wrong, "text/plain", "hi").await.0,
        StatusCode::NOT_FOUND
    );
    let other = path.replace(&format!("/hooks/{id}/"), &format!("/hooks/{}/", id + 1));
    assert_eq!(
        c.hook(&other, "text/plain", "hi").await.0,
        StatusCode::NOT_FOUND
    );

    // Too big.
    let big = "x".repeat(70 * 1024);
    assert_eq!(
        c.hook(&path, "text/plain", &big).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    // Bad JSON.
    assert_eq!(
        c.hook(&path, "application/json", "{nope").await.0,
        StatusCode::BAD_REQUEST
    );

    // Plain text and form; then the hourly limit (3).
    assert_eq!(
        c.hook(&path, "text/plain", "The washer is done").await.0,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        c.hook(
            &path,
            "application/x-www-form-urlencoded",
            "title=Door&message=Front+door+opened"
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let (status, _) = c.hook(&path, "text/plain", "one too many").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(c.entries(id).await.len(), 3);

    // A new token replaces the old one.
    let (status, fresh) = c
        .call(
            Method::POST,
            &format!("/api/v1/events/{id}/webhook"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let new_path = fresh["path"].as_str().unwrap();
    assert_ne!(new_path, path);
    assert_eq!(
        c.hook(&path, "text/plain", "old").await.0,
        StatusCode::NOT_FOUND
    );
    // (Still over the hour's limit.)
    assert_eq!(
        c.hook(new_path, "text/plain", "new").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );

    // Changing the settings keeps the token.
    let (status, _) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{id}"),
            json!({"config": {"max_per_hour": 100, "token_set": false}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, got) = c
        .call(Method::GET, &format!("/api/v1/channels/{id}"), Value::Null)
        .await;
    assert_eq!(got["config"]["token_set"], true);
    assert_eq!(got["config"]["max_per_hour"], 100);
}

#[tokio::test]
async fn page_watch_posts_changes() {
    let c = Ctx::new().await;
    let page = Arc::new(Mutex::new(
        "<html><head><title>Status</title></head><body><main><h1>Status</h1><p>All systems normal.</p><p>Checked 6:04 PM</p></main></body></html>".to_owned(),
    ));
    let url = page_server(page.clone()).await;
    let (status, preview) = c
        .call(
            Method::POST,
            "/api/v1/events/preview",
            json!({"type": "page_watch", "config": {"url": url}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["title"], "Watching: Status");
    let (status, ch) = c.call(Method::POST, "/api/v1/events", json!({"type": "page_watch", "config": {"url": url, "main_content": false}, "title": preview["title"]})).await;
    assert_eq!(status, StatusCode::CREATED, "{ch}");
    let id = ch["id"].as_i64().unwrap();
    let entries = c.entries(id).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["card"]["data"]["baseline"], true);

    // Only the clock changed: nothing to post.
    let next = page.lock().unwrap().replace("6:04 PM", "6:34 PM");
    *page.lock().unwrap() = next;
    c.call(
        Method::POST,
        &format!("/api/v1/channels/{id}/refresh"),
        Value::Null,
    )
    .await;
    assert_eq!(c.entries(id).await.len(), 1);

    let next = page
        .lock()
        .unwrap()
        .replace("All systems normal.", "Partial outage in Europe.");
    *page.lock().unwrap() = next;
    c.call(
        Method::POST,
        &format!("/api/v1/channels/{id}/refresh"),
        Value::Null,
    )
    .await;
    let entries = c.entries(id).await;
    assert_eq!(entries.len(), 2);
    let change = &entries[1];
    assert_eq!(change["card"]["type"], "page_change");
    assert_eq!(
        change["card"]["data"]["added"][0],
        "Partial outage in Europe."
    );
    assert_eq!(change["card"]["data"]["removed"][0], "All systems normal.");
    assert!(
        change["content"]
            .as_str()
            .unwrap()
            .contains("<ins>Partial outage in Europe.</ins>")
    );
}

#[tokio::test]
async fn price_tracker_posts_drops() {
    let c = Ctx::new().await;
    let product = |price: &str, availability: &str| {
        format!(
            r#"<html><head><title>Widget</title><script type="application/ld+json">{{"@context":"https://schema.org","@type":"Product","name":"Widget","offers":{{"@type":"Offer","price":"{price}","priceCurrency":"USD","availability":"https://schema.org/{availability}"}}}}</script></head><body></body></html>"#
        )
    };
    let page = Arc::new(Mutex::new(product("49.99", "InStock")));
    let url = page_server(page.clone()).await;
    let (status, ch) = c
        .call(
            Method::POST,
            "/api/v1/events",
            json!({"type": "price", "config": {"url": url, "target_price": 40}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ch}");
    let id = ch["id"].as_i64().unwrap();
    let entries = c.entries(id).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["card"]["type"], "price");
    assert_eq!(entries[0]["card"]["data"]["price"], 49.99);

    *page.lock().unwrap() = product("39.00", "InStock");
    c.call(
        Method::POST,
        &format!("/api/v1/channels/{id}/refresh"),
        Value::Null,
    )
    .await;
    let entries = c.entries(id).await;
    assert_eq!(
        entries.len(),
        2,
        "the tracker is updated in place, the drop is a new post"
    );
    assert_eq!(entries[0]["card"]["data"]["price"], 39.0);
    let drop = &entries[1];
    assert_eq!(drop["card"]["type"], "price_drop");
    assert!(
        drop["title"]
            .as_str()
            .unwrap()
            .starts_with("Price drop: Widget now $39.00")
    );
    let reasons = drop["card"]["data"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("target")) && reasons.contains(&json!("drop")));

    let (_, history) = c
        .call(
            Method::GET,
            &format!("/api/v1/events/{id}/history"),
            Value::Null,
        )
        .await;
    assert_eq!(history["points"].as_array().unwrap().len(), 2);
    assert_eq!(history["currency"], "USD");

    // A page that turns into a bot wall: the channel says so, history kept.
    *page.lock().unwrap() =
        "<html><head><title>Just a moment...</title></head><body>cf-chl-</body></html>".to_owned();
    c.call(
        Method::POST,
        &format!("/api/v1/channels/{id}/refresh"),
        Value::Null,
    )
    .await;
    let (_, got) = c
        .call(Method::GET, &format!("/api/v1/channels/{id}"), Value::Null)
        .await;
    let err = got["last_error"].as_str().unwrap();
    assert!(
        err.contains("refused the check") && err.contains("Last known price: $39.00"),
        "{err}"
    );
    let (_, history) = c
        .call(
            Method::GET,
            &format!("/api/v1/events/{id}/history"),
            Value::Null,
        )
        .await;
    assert_eq!(history["points"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn recognize_and_validate() {
    let c = Ctx::new().await;
    let (_, r) = c
        .call(
            Method::POST,
            "/api/v1/events/recognize",
            json!({"input": "https://crates.io/crates/serde"}),
        )
        .await;
    assert_eq!(r["suggestions"][0]["type"], "releases");
    assert_eq!(r["suggestions"][0]["config"]["source"], "crates");
    let (_, r) = c
        .call(
            Method::POST,
            "/api/v1/events/recognize",
            json!({"input": "https://www.amazon.com/dp/B0D1XD1ZV3"}),
        )
        .await;
    assert_eq!(r["suggestions"][0]["type"], "price");
    assert_eq!(r["suggestions"][1]["type"], "page_watch");

    let (status, _) = c
        .call(Method::POST, "/api/v1/events", json!({"type": "nope"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = c
        .call(
            Method::POST,
            "/api/v1/events",
            json!({"type": "page_watch", "config": {"url": "file:///etc/passwd"}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = c
        .call(
            Method::POST,
            "/api/v1/events",
            json!({"type": "releases", "config": {"source": "github", "name": "not a repo"}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Keys are stored, never returned.
    let (status, keys) = c
        .call(
            Method::PUT,
            "/api/v1/events/integrations",
            json!({"github_token": "ghp_abcdefghijklmnop"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        keys,
        json!({"github_token_set": true, "keepa_api_key_set": false})
    );
}
