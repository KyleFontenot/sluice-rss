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

#[tokio::test]
async fn healthz_and_unknown_routes() {
    let t = TestApp::new().await;
    let (status, body) = t.send(Method::GET, "/healthz", &[], Body::empty()).await;
    assert_eq!(
        (status, body["status"].as_str()),
        (StatusCode::OK, Some("ok"))
    );
    let (status, body) = t
        .send(Method::GET, "/healthcheck", &[], Body::empty())
        .await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, Some("OK")));
    let (status, _) = t.send(Method::GET, "/nope", &[], Body::empty()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---- Miniflux ----------------------------------------------------------------

#[tokio::test]
async fn miniflux_client_flow() {
    let t = TestApp::new().await;
    let feed_url = feed_server().await;

    // Unauthenticated: Miniflux's exact error.
    let (status, body) = t.json(Method::GET, "/v1/me", &[], Value::Null).await;
    assert_eq!(
        (status, body["error_message"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("access unauthorized"))
    );

    // API key auth, using a token minted through the native API.
    let bearer = format!("Bearer {}", t.token().await);
    let (_, created) = t
        .json(
            Method::POST,
            "/api/v1/tokens",
            &[("authorization", bearer.as_str())],
            json!({"name": "Miniflux app"}),
        )
        .await;
    let key = created["token"].as_str().unwrap().to_owned();
    let auth = [("x-auth-token", key.as_str())];

    let (_, me) = t.json(Method::GET, "/v1/me", &auth, Value::Null).await;
    assert_eq!(
        (me["username"].as_str(), me["is_admin"].as_bool()),
        (Some("kyle"), Some(true))
    );
    let (_, version) = t.json(Method::GET, "/v1/version", &auth, Value::Null).await;
    assert!(version["version"].as_str().unwrap().starts_with("2."));

    let (status, cat) = t
        .json(
            Method::POST,
            "/v1/categories",
            &auth,
            json!({"title": "Keyboards"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, created) = t
        .json(
            Method::POST,
            "/v1/feeds",
            &auth,
            json!({"feed_url": feed_url, "category_id": cat["id"]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let feed_id = created["feed_id"].as_i64().unwrap();

    let (_, feeds) = t.json(Method::GET, "/v1/feeds", &auth, Value::Null).await;
    let feed = &feeds[0];
    assert_eq!(
        (feed["title"].as_str(), feed["category"]["title"].as_str()),
        (Some("Keyboard Weekly"), Some("Keyboards"))
    );
    assert!(feed["checked_at"].as_str().unwrap().starts_with("20"));

    let (_, cats) = t
        .json(
            Method::GET,
            "/v1/categories?counts=true",
            &auth,
            Value::Null,
        )
        .await;
    let kb = cats
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["title"] == "Keyboards")
        .unwrap();
    assert_eq!(
        (kb["feed_count"].as_i64(), kb["total_unread"].as_i64()),
        (Some(1), Some(3))
    );

    // Default direction is ascending, as in Miniflux; repeated status params work.
    let (_, list) = t
        .json(
            Method::GET,
            "/v1/entries?status=unread&status=read&order=published_at&limit=2",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(list["total"], 3);
    assert_eq!(list["entries"][0]["title"], "Lubing switches");
    assert_eq!(list["entries"][0]["feed"]["category"]["title"], "Keyboards");
    let first = list["entries"][0]["id"].as_i64().unwrap();

    let (status, _) = t
        .json(
            Method::PUT,
            "/v1/entries",
            &auth,
            json!({"entry_ids": [first], "status": "read"}),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = t
        .json(
            Method::PUT,
            &format!("/v1/entries/{first}/bookmark"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, entry) = t
        .json(
            Method::GET,
            &format!("/v1/entries/{first}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(
        (entry["status"].as_str(), entry["starred"].as_bool()),
        (Some("read"), Some(true))
    );

    let (_, counters) = t
        .json(Method::GET, "/v1/feeds/counters", &auth, Value::Null)
        .await;
    assert_eq!(counters["unreads"][feed_id.to_string()], 2);
    assert_eq!(counters["reads"][feed_id.to_string()], 1);

    let (_, ids) = t
        .json(
            Method::GET,
            "/v1/entries/ids?status=unread",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(ids["entry_ids"].as_array().unwrap().len(), 2);

    let (status, _) = t
        .json(
            Method::PUT,
            &format!("/v1/feeds/{feed_id}/mark-all-as-read"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, unread) = t
        .json(
            Method::GET,
            &format!("/v1/feeds/{feed_id}/entries?status=unread"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(unread["total"], 0);

    // Updates answer 201 with the updated object.
    let (status, updated) = t
        .json(
            Method::PUT,
            &format!("/v1/feeds/{feed_id}"),
            &auth,
            json!({"title": "KB"}),
        )
        .await;
    assert_eq!(
        (status, updated["title"].as_str()),
        (StatusCode::CREATED, Some("KB"))
    );

    let (status, _) = t
        .json(
            Method::GET,
            "/v1/entries?direction=sideways",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = t
        .json(Method::GET, "/v1/entries?feed_id=999", &auth, Value::Null)
        .await;
    assert_eq!(
        (status, body["error_message"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid feed ID"))
    );

    // OPML export, then import reports the feed as existing.
    let (status, opml) = t
        .send(Method::GET, "/v1/export", &auth, Body::empty())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, report) = t
        .send(
            Method::POST,
            "/v1/import",
            &auth,
            Body::from(opml.as_str().unwrap().to_owned()),
        )
        .await;
    assert_eq!(
        (status, report["existing"].as_i64()),
        (StatusCode::CREATED, Some(1))
    );

    // Deleting a category keeps its feeds.
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/v1/categories/{}", cat["id"]),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, feeds) = t.json(Method::GET, "/v1/feeds", &auth, Value::Null).await;
    assert_eq!(
        feeds[0]["category"]["title"],
        sluice_store::DEFAULT_CATEGORY
    );
}

#[tokio::test]
async fn miniflux_basic_auth_and_cors() {
    let t = TestApp::new().await;
    let header = basic("kyle", PASSWORD);
    let (status, me) = t
        .json(
            Method::GET,
            "/v1/me",
            &[("authorization", header.as_str())],
            Value::Null,
        )
        .await;
    assert_eq!(
        (status, me["username"].as_str()),
        (StatusCode::OK, Some("kyle"))
    );

    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/v1/feeds")
        .body(Body::empty())
        .unwrap();
    let res = t.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(res.headers()["access-control-allow-origin"], "*");
}

// ---- Google Reader -----------------------------------------------------------

fn form(pairs: &[(&str, &str)]) -> Body {
    Body::from(
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish(),
    )
}

#[tokio::test]
async fn google_reader_client_flow() {
    let t = TestApp::new().await;
    let feed_url = feed_server().await;
    let ct = ("content-type", "application/x-www-form-urlencoded");

    let (status, body) = t
        .send(
            Method::POST,
            "/accounts/ClientLogin",
            &[ct],
            form(&[("Email", "kyle"), ("Passwd", "wrong")]),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let (status, body) = t
        .send(
            Method::POST,
            "/accounts/ClientLogin",
            &[ct],
            form(&[("Email", "kyle"), ("Passwd", PASSWORD)]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let text = body.as_str().unwrap();
    let auth_token = text
        .lines()
        .find_map(|l| l.strip_prefix("Auth="))
        .unwrap()
        .to_owned();
    assert!(text.starts_with("SID="));
    let header = format!("GoogleLogin auth={auth_token}");
    let auth = ("authorization", header.as_str());

    let (status, token) = t
        .send(Method::GET, "/reader/api/0/token", &[auth], Body::empty())
        .await;
    assert_eq!(
        (status, token.as_str().map(str::len)),
        (StatusCode::OK, Some(57))
    );

    // Subscribe into a new label.
    let (status, body) = t
        .send(
            Method::POST,
            "/reader/api/0/subscription/edit",
            &[auth, ct],
            form(&[
                ("ac", "subscribe"),
                ("s", &format!("feed/{feed_url}")),
                ("a", "user/-/label/Hobbies"),
                ("T", "x"),
            ]),
        )
        .await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, Some("OK")));

    let (_, subs) = t
        .send(
            Method::GET,
            "/reader/api/0/subscription/list?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    let sub = &subs["subscriptions"][0];
    assert_eq!(sub["categories"][0]["id"], "user/-/label/Hobbies");
    let stream = sub["id"].as_str().unwrap().to_owned();

    let (_, tags) = t
        .send(
            Method::GET,
            "/reader/api/0/tag/list?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    assert!(
        tags["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "user/-/label/Hobbies")
    );

    let (_, counts) = t
        .send(
            Method::GET,
            "/reader/api/0/unread-count?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    let reading = counts["unreadcounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == READING_LIST_ID)
        .unwrap();
    assert_eq!(reading["count"], 3);

    // Unread ids, newest first, paged with continuation.
    let (_, ids) = t
        .send(
            Method::GET,
            "/reader/api/0/stream/items/ids?output=json&s=user/-/state/com.google/reading-list&xt=user/-/state/com.google/read&n=2",
            &[auth],
            Body::empty(),
        )
        .await;
    assert_eq!(ids["itemRefs"].as_array().unwrap().len(), 2);
    assert_eq!(ids["continuation"], "2");
    let first = ids["itemRefs"][0]["id"].as_str().unwrap().to_owned();

    // Contents by short decimal id; items carry the long hex id.
    let (_, contents) = t
        .send(
            Method::POST,
            "/reader/api/0/stream/items/contents?output=json",
            &[auth, ct],
            form(&[("i", &first)]),
        )
        .await;
    let item = &contents["items"][0];
    assert_eq!(item["title"], "Keycap profiles");
    assert!(
        item["id"]
            .as_str()
            .unwrap()
            .starts_with("tag:google.com,2005:reader/item/")
    );
    assert_eq!(item["origin"]["streamId"], stream);
    let long_id = item["id"].as_str().unwrap().to_owned();

    // Mark read and star using the long id.
    let (_, body) = t
        .send(
            Method::POST,
            "/reader/api/0/edit-tag",
            &[auth, ct],
            form(&[
                ("i", &long_id),
                ("a", "user/-/state/com.google/read"),
                ("a", "user/-/state/com.google/starred"),
            ]),
        )
        .await;
    assert_eq!(body.as_str(), Some("OK"));
    let (_, starred) = t
        .send(
            Method::GET,
            "/reader/api/0/stream/contents/user/-/state/com.google/starred?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    let item = &starred["items"][0];
    assert_eq!(item["title"], "Keycap profiles");
    let categories = item["categories"].as_array().unwrap();
    assert!(categories.contains(&json!("user/-/state/com.google/read")));
    assert!(categories.contains(&json!("user/-/label/Hobbies")));

    // Encoded stream id in the path works too.
    let encoded = format!(
        "/reader/api/0/stream/contents/{}?output=json",
        stream.replace('/', "%2F")
    );
    let (status, by_feed) = t.send(Method::GET, &encoded, &[auth], Body::empty()).await;
    assert_eq!(
        (status, by_feed["items"].as_array().unwrap().len()),
        (StatusCode::OK, 3)
    );

    // Mark the label read; rename it; then unsubscribe.
    let (_, body) = t
        .send(
            Method::POST,
            "/reader/api/0/mark-all-as-read",
            &[auth, ct],
            form(&[("s", "user/-/label/Hobbies")]),
        )
        .await;
    assert_eq!(body.as_str(), Some("OK"));
    let (_, counts) = t
        .send(
            Method::GET,
            "/reader/api/0/unread-count?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    let reading = counts["unreadcounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == READING_LIST_ID)
        .unwrap();
    assert_eq!(reading["count"], 0);

    let (_, body) = t
        .send(
            Method::POST,
            "/reader/api/0/rename-tag",
            &[auth, ct],
            form(&[
                ("s", "user/-/label/Hobbies"),
                ("dest", "user/-/label/Making"),
            ]),
        )
        .await;
    assert_eq!(body.as_str(), Some("OK"));
    let (_, body) = t
        .send(
            Method::POST,
            "/reader/api/0/subscription/edit",
            &[auth, ct],
            form(&[("ac", "unsubscribe"), ("s", &stream)]),
        )
        .await;
    assert_eq!(body.as_str(), Some("OK"));
    let (_, subs) = t
        .send(
            Method::GET,
            "/reader/api/0/subscription/list?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    assert!(subs["subscriptions"].as_array().unwrap().is_empty());
}

const READING_LIST_ID: &str = "user/-/state/com.google/reading-list";

#[tokio::test]
async fn google_reader_rejects_bad_token() {
    let t = TestApp::new().await;
    let (status, _) = t
        .send(
            Method::GET,
            "/reader/api/0/user-info",
            &[("authorization", "GoogleLogin auth=bogus")],
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
