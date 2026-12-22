//! End-to-end API tests: in-memory database, a local feed server, and
//! requests sent straight into the router.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use axum::routing::get;
use base64::Engine as _;
use serde_json::{Value, json};
use sluice_sources::Engine;
use sluice_store::Store;
use tower::ServiceExt;

use crate::{AppState, router};

pub const RSS: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel>
<title>Keyboard Weekly</title><link>https://kb.example/</link>
<item><title>Lubing switches</title><link>https://kb.example/1</link><guid>kb-1</guid>
  <pubDate>Mon, 14 Dec 2026 10:00:00 GMT</pubDate><description>Use a thin brush</description></item>
<item><title>Split boards</title><link>https://kb.example/2</link><guid>kb-2</guid>
  <pubDate>Tue, 15 Dec 2026 10:00:00 GMT</pubDate><description>Ergonomics for everyone</description></item>
<item><title>Keycap profiles</title><link>https://kb.example/3</link><guid>kb-3</guid>
  <pubDate>Wed, 16 Dec 2026 10:00:00 GMT</pubDate><description>SA, DSA, Cherry</description></item>
</channel></rss>"#;

/// Serves `RSS` at `/feed.xml` on a random local port.
pub async fn feed_server() -> String {
    let app = Router::new().route(
        "/feed.xml",
        get(|| async { ([(header::CONTENT_TYPE, "application/rss+xml")], RSS) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/feed.xml")
}

pub struct TestApp {
    pub app: Router,
    pub store: Store,
}

pub const PASSWORD: &str = "correct horse battery";

impl TestApp {
    pub async fn new() -> Self {
        let store = Store::open_in_memory().await.unwrap();
        let hash = sluice_core::auth::hash_password(PASSWORD).unwrap();
        store.create_user("kyle", &hash, true).await.unwrap();
        let engine = Engine::new(store.clone(), 30, 2).unwrap();
        Self {
            app: router(AppState::new(engine, false)),
            store,
        }
    }

    /// Sends a request; returns status and body (JSON when it parses, else a string).
    pub async fn send(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Body,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 10 * 1024 * 1024).await.unwrap();
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        (status, value)
    }

    pub async fn json(
        &self,
        method: Method,
        uri: &str,
        auth: &[(&str, &str)],
        body: Value,
    ) -> (StatusCode, Value) {
        let mut headers = auth.to_vec();
        headers.push(("content-type", "application/json"));
        self.send(method, uri, &headers, Body::from(body.to_string()))
            .await
    }

    pub async fn token(&self) -> String {
        let (status, body) = self
            .json(
                Method::POST,
                "/api/v1/auth/login",
                &[],
                json!({"username": "kyle", "password": PASSWORD, "device_name": "test"}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["token"].as_str().unwrap().to_owned()
    }
}

pub fn basic(user: &str, pass: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
    )
}

#[tokio::test]
async fn login_and_token_lifecycle() {
    let t = TestApp::new().await;
    let (status, _) = t.json(Method::GET, "/api/v1/me", &[], Value::Null).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/auth/login",
            &[],
            json!({"username": "kyle", "password": "wrong"}),
        )
        .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("wrong username or password"))
    );

    let token = t.token().await;
    let bearer = format!("Bearer {token}");
    let auth = [("authorization", bearer.as_str())];
    let (status, me) = t.json(Method::GET, "/api/v1/me", &auth, Value::Null).await;
    assert_eq!(
        (status, me["username"].as_str()),
        (StatusCode::OK, Some("kyle"))
    );

    let (_, tokens) = t
        .json(Method::GET, "/api/v1/tokens", &auth, Value::Null)
        .await;
    assert_eq!(tokens["tokens"][0]["current"], true);

    let (status, _) = t
        .json(Method::POST, "/api/v1/auth/logout", &auth, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = t.json(Method::GET, "/api/v1/me", &auth, Value::Null).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_rate_limit() {
    let t = TestApp::new().await;
    for _ in 0..10 {
        t.json(
            Method::POST,
            "/api/v1/auth/login",
            &[],
            json!({"username": "kyle", "password": "nope"}),
        )
        .await;
    }
    // Even the right password is refused while blocked.
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/auth/login",
            &[],
            json!({"username": "kyle", "password": PASSWORD}),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn subscribe_read_star_sync_and_opml() {
    let t = TestApp::new().await;
    let feed_url = feed_server().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];

    let (_, cat) = t
        .json(
            Method::POST,
            "/api/v1/categories",
            &auth,
            json!({"title": "Hobbies"}),
        )
        .await;
    let (status, feed) = t
        .json(
            Method::POST,
            "/api/v1/feeds",
            &auth,
            json!({"url": feed_url, "category_id": cat["id"]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{feed}");
    assert_eq!(
        (feed["title"].as_str(), feed["unread_count"].as_i64()),
        (Some("Keyboard Weekly"), Some(3))
    );
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/feeds",
            &auth,
            json!({"url": feed_url}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // First sync: everything so far.
    let (_, first) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    assert_eq!(first["entries"].as_array().unwrap().len(), 3);
    assert_eq!(first["feeds"].as_array().unwrap().len(), 1);
    assert_eq!(first["has_more"], false);
    let cursor = first["cursor"].as_i64().unwrap();

    // Newest first; search works.
    let (_, list) = t
        .json(
            Method::GET,
            "/api/v1/entries?status=unread&limit=2",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(
        (list["total"].as_i64(), list["entries"][0]["title"].as_str()),
        (Some(3), Some("Keycap profiles"))
    );
    let (_, found) = t
        .json(
            Method::GET,
            "/api/v1/entries?q=ergonomics",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(found["total"], 1);

    let newest = list["entries"][0]["id"].as_i64().unwrap();
    let (_, changed) = t
        .json(
            Method::POST,
            "/api/v1/entries/state",
            &auth,
            json!({"ids": [newest, 999_999], "status": "read", "starred": true}),
        )
        .await;
    assert_eq!(changed["changed"], 1);

    // Delta sync after the cursor carries just that entry.
    let (_, delta) = t
        .json(
            Method::GET,
            &format!("/api/v1/sync?since={cursor}"),
            &auth,
            Value::Null,
        )
        .await;
    let entries = delta["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        (
            entries[0]["status"].as_str(),
            entries[0]["starred"].as_bool()
        ),
        (Some("read"), Some(true))
    );

    let (_, marked) = t
        .json(
            Method::POST,
            "/api/v1/entries/mark-read",
            &auth,
            json!({"category_id": cat["id"]}),
        )
        .await;
    assert_eq!(marked["changed"], 2);

    // OPML out and back in (to a fresh account it would import 1 feed; here it's already there).
    let (status, opml) = t
        .send(Method::GET, "/api/v1/opml", &auth, Body::empty())
        .await;
    assert_eq!(status, StatusCode::OK);
    let opml = opml.as_str().unwrap().to_owned();
    assert!(opml.contains("Keyboard Weekly") && opml.contains("Hobbies"));
    let (_, report) = t
        .send(Method::POST, "/api/v1/opml", &auth, Body::from(opml))
        .await;
    assert_eq!(report["already_subscribed"], 1);

    // Deleting the feed shows up as deletions in sync.
    let feed_id = feed["id"].as_i64().unwrap();
    let (_, before_delete) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/feeds/{feed_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, after) = t
        .json(
            Method::GET,
            &format!("/api/v1/sync?since={}", before_delete["cursor"]),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(after["deleted"]["feeds"], json!([feed_id]));
    assert_eq!(after["deleted"]["entries"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn basic_auth_works_for_native_too() {
    let t = TestApp::new().await;
    let header = basic("kyle", PASSWORD);
    let (status, me) = t
        .json(
            Method::GET,
            "/api/v1/me",
            &[("authorization", header.as_str())],
            Value::Null,
        )
        .await;
    assert_eq!(
        (status, me["username"].as_str()),
        (StatusCode::OK, Some("kyle"))
    );
    let wrong = basic("kyle", "nope");
    let (status, _) = t
        .json(
            Method::GET,
            "/api/v1/me",
            &[("authorization", wrong.as_str())],
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
