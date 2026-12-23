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
    pub engine: std::sync::Arc<Engine>,
    pub ai: std::sync::Arc<sluice_ai::Ai>,
}

pub const PASSWORD: &str = "correct horse battery";

impl TestApp {
    /// The guard on, with the loopback addresses the test servers use
    /// allowlisted.
    pub async fn new() -> Self {
        let policy = sluice_net::FetchPolicy::strict()
            .with_allowlist("127.0.0.1, ::1")
            .unwrap();
        Self::with_fetch_policy(policy).await
    }

    pub async fn with_fetch_policy(policy: sluice_net::FetchPolicy) -> Self {
        let store = Store::open_in_memory().await.unwrap();
        let hash = sluice_core::auth::hash_password(PASSWORD).unwrap();
        store.create_user("kyle", &hash, true).await.unwrap();
        let engine = Engine::new(store.clone(), 30, 2, policy.clone()).unwrap();
        let ai = sluice_ai::Ai::new(store.clone(), Default::default(), &policy);
        Self {
            app: router(AppState::new(engine.clone(), ai.clone(), false)),
            engine,
            store,
            ai,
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

    let (status, cat) = t
        .json(
            Method::POST,
            "/api/v1/feeds",
            &auth,
            json!({"title": "Hobbies"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{cat}");
    let (status, feed) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": feed_url, "feed_ids": [cat["id"]]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{feed}");
    assert_eq!(
        (feed["title"].as_str(), feed["unread_count"].as_i64()),
        (Some("Keyboard Weekly"), Some(3))
    );
    assert_eq!(feed["feed_ids"], json!([cat["id"]]));
    assert_eq!(feed["kind"], "regular");
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/channels",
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
    assert_eq!(first["channels"].as_array().unwrap().len(), 1);
    // The new Feed and the default one, and the membership.
    assert_eq!(first["feeds"].as_array().unwrap().len(), 2);
    assert_eq!(
        first["memberships"],
        json!([{"feed_id": cat["id"], "channel_id": feed["id"], "weight": 1.0, "ai_triage": null, "position": 0}])
    );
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
            json!({"feed_id": cat["id"]}),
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
    assert_eq!(report["created"], 0);
    assert_eq!(report["invalid"], json!([]));
    let bad = r#"<?xml version="1.0"?><opml version="2.0"><body>
        <outline text="Bad" xmlUrl="ftp://example.com/feed.xml"/></body></opml>"#;
    let (status, report) = t
        .send(Method::POST, "/api/v1/opml", &auth, Body::from(bad))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        report,
        json!({"created": 0, "already_subscribed": 0, "invalid": ["ftp://example.com/feed.xml"]})
    );

    // Deleting the feed shows up as deletions in sync.
    let feed_id = feed["id"].as_i64().unwrap();
    let (_, before_delete) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/channels/{feed_id}"),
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
    assert_eq!(after["deleted"]["channels"], json!([feed_id]));
    assert_eq!(
        after["deleted"]["memberships"],
        json!([[cat["id"], feed_id]])
    );
    assert_eq!(after["deleted"]["feeds"], json!([]));
    assert_eq!(after["deleted"]["entries"].as_array().unwrap().len(), 3);
    // The Feed it was in is reported again, now with no channels.
    assert_eq!(after["feeds"][0]["channel_count"], 0);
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
    assert_eq!(feeds[0]["category"]["title"], sluice_store::DEFAULT_FEED);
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

// ---- curation ----------------------------------------------------------------

#[tokio::test]
async fn rules_filtered_bin_and_rescue() {
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let feed_url = feed_server().await;
    let (_, feed) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": feed_url}),
        )
        .await;
    let feed_id = feed["id"].as_i64().unwrap();

    let (status, body) = t
        .json(Method::POST, "/api/v1/rules", &auth, json!({"field": "title", "match_type": "regex", "pattern": "(unclosed", "action": "mute"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/rules",
            &auth,
            json!({"field": "title", "pattern": "x", "action": "explode"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Every match type can be stored (the table's CHECK constraint agrees).
    for match_type in ["contains", "words", "regex"] {
        let (status, body) = t
            .json(Method::POST, "/api/v1/rules", &auth, json!({"field": "title", "match_type": match_type, "pattern": "zzz-never", "action": "mark_read"}))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{match_type}: {body}");
        let id = body["id"].as_i64().unwrap();
        let (status, _) = t
            .send(
                Method::DELETE,
                &format!("/api/v1/rules/{id}"),
                &auth,
                Body::empty(),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    // Preview first, then save and run over stored entries.
    let (_, preview) = t
        .json(
            Method::POST,
            "/api/v1/rules/test",
            &auth,
            json!({"field": "any", "pattern": "ERGONOMICS"}),
        )
        .await;
    assert_eq!(preview["count"], 1);
    assert_eq!(preview["entries"][0]["title"], "Split boards");

    let (status, rule) = t
        .json(
            Method::POST,
            "/api/v1/rules",
            &auth,
            json!({"name": "No split talk", "field": "title", "pattern": "split", "action": "mute", "channel_id": feed_id}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{rule}");
    let rule_id = rule["id"].as_i64().unwrap();
    let (_, ran) = t
        .json(
            Method::POST,
            &format!("/api/v1/rules/{rule_id}/run"),
            &auth,
            json!({}),
        )
        .await;
    assert_eq!(ran["matched"], 1);

    let (_, unread) = t
        .json(
            Method::GET,
            "/api/v1/entries?status=unread",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(unread["total"], 2);
    let (_, bin) = t
        .json(
            Method::GET,
            "/api/v1/entries?filtered=true",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(bin["total"], 1);
    assert_eq!(bin["entries"][0]["filtered_reason"], "Rule: No split talk");
    let muted = bin["entries"][0]["id"].as_i64().unwrap();

    let (status, rescued) = t
        .json(
            Method::POST,
            &format!("/api/v1/entries/{muted}/rescue"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            rescued["status"].as_str(),
            rescued["filtered_reason"].as_str()
        ),
        (Some("unread"), None)
    );
    let (status, _) = t
        .json(
            Method::POST,
            &format!("/api/v1/entries/{muted}/rescue"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not in the bin any more");

    let (_, updated) = t
        .json(
            Method::PATCH,
            &format!("/api/v1/rules/{rule_id}"),
            &auth,
            json!({"enabled": false}),
        )
        .await;
    assert_eq!(
        (updated["enabled"].as_bool(), updated["pattern"].as_str()),
        (Some(false), Some("split"))
    );
    let (_, list) = t
        .json(Method::GET, "/api/v1/rules", &auth, Value::Null)
        .await;
    assert_eq!(list["rules"].as_array().unwrap().len(), 1);
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/rules/{rule_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn feed_settings_and_retention() {
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let feed_url = feed_server().await;
    let (_, feed) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": feed_url}),
        )
        .await;
    let id = feed["id"].as_i64().unwrap();

    let (status, _) = t
        .json(
            Method::PATCH,
            &format!("/api/v1/channels/{id}"),
            &auth,
            json!({"scraper_selector": "[[["}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, feed) = t
        .json(
            Method::PATCH,
            &format!("/api/v1/channels/{id}"),
            &auth,
            json!({"full_text": true, "scraper_selector": "article .body"}),
        )
        .await;
    assert_eq!(
        (
            feed["full_text"].as_bool(),
            feed["scraper_selector"].as_str()
        ),
        (Some(true), Some("article .body"))
    );
    // The Miniflux API shows the same settings under its own names.
    let header = basic("kyle", PASSWORD);
    let (_, mf) = t
        .json(
            Method::GET,
            &format!("/v1/feeds/{id}"),
            &[("authorization", header.as_str())],
            Value::Null,
        )
        .await;
    assert_eq!(
        (mf["crawler"].as_bool(), mf["scraper_rules"].as_str()),
        (Some(true), Some("article .body"))
    );

    let (_, defaults) = t
        .json(Method::GET, "/api/v1/retention", &auth, Value::Null)
        .await;
    assert_eq!(defaults["effective"]["keep_read_days"], 60);
    assert_eq!(defaults["policy"]["keep_read_days"], Value::Null);

    let (_, user) = t
        .json(
            Method::PUT,
            "/api/v1/retention",
            &auth,
            json!({"keep_read_days": 30}),
        )
        .await;
    assert_eq!(user["effective"]["keep_read_days"], 30);
    let (_, per_feed) = t
        .json(
            Method::PUT,
            &format!("/api/v1/channels/{id}/retention"),
            &auth,
            json!({"keep_last": 2, "expire_unread_days": 0}),
        )
        .await;
    assert_eq!(per_feed["policy"]["keep_last"], 2);
    assert_eq!(
        per_feed["effective"]["keep_read_days"], 30,
        "inherited from the user"
    );
    assert_eq!(
        per_feed["effective"]["expire_unread_days"], 0,
        "0 means never"
    );
    let (status, _) = t
        .json(
            Method::PUT,
            &format!("/api/v1/channels/{id}/retention"),
            &auth,
            json!({"keep_last": -1}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = t
        .json(
            Method::GET,
            "/api/v1/channels/999/retention",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sync_reports_removed_entries_and_resets_old_cursors() {
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let feed_url = feed_server().await;
    t.json(
        Method::POST,
        "/api/v1/channels",
        &auth,
        json!({"url": feed_url}),
    )
    .await;

    let (_, first) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    assert_eq!(first["reset"], false);
    assert_eq!(first["entries"].as_array().unwrap().len(), 3);
    let cursor = first["cursor"].as_i64().unwrap();
    let removed = first["entries"][0]["id"].as_i64().unwrap();

    t.json(
        Method::POST,
        "/api/v1/entries/state",
        &auth,
        json!({"ids": [removed], "status": "removed"}),
    )
    .await;
    let (_, next) = t
        .json(
            Method::GET,
            &format!("/api/v1/sync?since={cursor}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(next["deleted"]["entries"], json!([removed]));
    assert!(next["entries"].as_array().unwrap().is_empty());

    // Once old tombstones are compacted away, an older cursor must start over.
    sqlx::query("INSERT INTO changes (user_id, object_type, object_id, op, at) VALUES (1, 'feed', 77, 'delete', '2020-01-01T00:00:00.000Z')")
        .execute(t.store.pool())
        .await
        .unwrap();
    t.store.compact_changes().await.unwrap();
    let (_, stale) = t
        .json(
            Method::GET,
            &format!("/api/v1/sync?since={cursor}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(stale["reset"], true);
    let (_, fresh) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    assert_eq!(fresh["reset"], false);
    assert_eq!(fresh["entries"].as_array().unwrap().len(), 2);
}

const ARTICLE: &str = r#"<!doctype html><html><head><title>Hand planes, explained</title>
<meta name="author" content="A. Joiner"></head><body><nav>Home Shop</nav>
<article><h1>Hand planes, explained</h1>
<p>A jack plane is the first plane most woodworkers should buy. It flattens, it trues edges
and it removes stock quickly when the iron is cambered. Set the chipbreaker close for
figured wood and further back for roughing work.</p>
<p>A smoothing plane comes next. Its short sole follows the board, so it leaves a finished
surface rather than a flat one. Keep the iron sharp and take thin shavings.</p>
<p>The jointer plane is long, which is what lets it straighten an edge for glue-ups.</p>
</article></body></html>"#;

#[tokio::test]
async fn save_for_later() {
    let app = Router::new()
        .route(
            "/feed.xml",
            get(|| async { ([(header::CONTENT_TYPE, "application/rss+xml")], RSS) }),
        )
        .route(
            "/planes",
            get(|| async { ([(header::CONTENT_TYPE, "text/html")], ARTICLE) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let (status, feed) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": format!("http://{addr}/feed.xml")}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{feed}");
    let (_, list) = t
        .json(Method::GET, "/api/v1/entries?limit=10", &auth, Value::Null)
        .await;
    let first = list["entries"][0]["id"].as_i64().unwrap();
    assert!(list["entries"][0]["saved_at"].is_null());

    // Save an entry: it shows on the reading list and in sync.
    let (_, sync0) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    let cursor = sync0["cursor"].as_i64().unwrap();
    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/entries/state",
            &auth,
            json!({"ids": [first], "saved": true}),
        )
        .await;
    assert_eq!(
        (status, body["changed"].as_i64()),
        (StatusCode::OK, Some(1))
    );
    let (_, saved) = t
        .json(
            Method::GET,
            "/api/v1/entries?saved=true&order=saved",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(saved["total"], 1);
    assert!(saved["entries"][0]["saved_at"].is_string());
    let (_, sync1) = t
        .json(
            Method::GET,
            &format!("/api/v1/sync?since={cursor}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(sync1["entries"][0]["id"].as_i64(), Some(first));

    // Retention never removes a saved entry.
    t.store
        .set_entries_state(1, &[first], Some(sluice_store::EntryStatus::Read), None)
        .await
        .unwrap();
    let feed_id = feed["id"].as_i64().unwrap();
    let policy = sluice_store::Retention {
        keep_last: Some(1),
        ..sluice_store::Retention::DEFAULT
    };
    t.store.prune_channel(feed_id, policy).await.unwrap();
    let (_, kept) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries/{first}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(kept["status"], "read");

    // Save a page from outside any feed; saving it again doesn't duplicate it.
    let page_url = format!("http://{addr}/planes?utm_source=share");
    let (status, page) = t
        .json(
            Method::POST,
            "/api/v1/saved",
            &auth,
            json!({"url": page_url}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{page}");
    assert_eq!(page["title"], "Hand planes, explained");
    assert!(page["content"].as_str().unwrap().contains("jack plane"));
    assert!(page["full_text"].as_bool().unwrap());
    assert!(page["saved_at"].is_string());
    let (_, again) = t
        .json(
            Method::POST,
            "/api/v1/saved",
            &auth,
            json!({"url": page_url}),
        )
        .await;
    assert_eq!(again["id"], page["id"]);
    let (_, feeds) = t
        .json(Method::GET, "/api/v1/channels", &auth, Value::Null)
        .await;
    let kinds: Vec<&str> = feeds["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.iter().filter(|k| **k == "saved").count(), 1);
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/saved",
            &auth,
            json!({"url": "not a url"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Unsave; Miniflux's save button saves too.
    t.json(
        Method::POST,
        "/api/v1/entries/state",
        &auth,
        json!({"ids": [first], "saved": false}),
    )
    .await;
    let (_, saved) = t
        .json(
            Method::GET,
            "/api/v1/entries?saved=true",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(saved["total"], 1);
    let (status, _) = t
        .send(
            Method::POST,
            &format!("/v1/entries/{first}/save"),
            &[("authorization", &basic("kyle", PASSWORD))],
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (_, saved) = t
        .json(
            Method::GET,
            "/api/v1/entries?saved=true",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(saved["total"], 2);
}

const AI_RSS: &str = r#"<?xml version="1.0"?><rss version="2.0"><channel>
<title>Gadget Blog</title><link>https://gadgets.example/</link>
<item><title>Best headphone deals this week</title><link>https://gadgets.example/deals</link><guid>g-1</guid>
  <description>Save 40% with our affiliate links.</description></item>
<item><title>How noise cancelling actually works</title><link>https://gadgets.example/anc</link><guid>g-2</guid>
  <description>Microphones listen to the room and the driver plays the inverse wave. It works best on steady low sounds such as engines, and worst on voices.</description></item>
<item><title>Sponsored: Try our VPN</title><link>https://gadgets.example/vpn</link><guid>g-3</guid>
  <description>Fast and private.</description></item>
</channel></rss>"#;

/// A fake OpenAI-compatible endpoint. Triage calls the "deals" post an ad;
/// model "thinker" only ever thinks. Every user prompt is recorded.
pub(crate) async fn fake_llm(prompts: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> String {
    use axum::Json;
    use axum::routing::post;
    let app = Router::new()
        .route(
            "/feed.xml",
            get(|| async { ([(header::CONTENT_TYPE, "application/rss+xml")], AI_RSS) }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let prompts = prompts.clone();
                async move {
                    let system = body["messages"][0]["content"].as_str().unwrap_or("").to_owned();
                    let user = body["messages"][1]["content"].as_str().unwrap_or("").to_owned();
                    prompts.lock().unwrap().push(user.clone());
                    if body["model"] == "thinker" {
                        return Json(json!({"choices": [{"finish_reason": "length",
                            "message": {"content": "", "reasoning_content": "Let me think..."}}]}));
                    }
                    let reply = if system.contains("You sort entries") {
                        let count = user.matches("\nTitle: ").count();
                        let list: Vec<Value> = (1..=count)
                            .map(|n| {
                                let block = user.split(&format!("\n{n}. Feed:")).nth(1).unwrap_or("");
                                let title = block.lines().nth(1).unwrap_or("");
                                if title.contains("deals") {
                                    json!({"n": n, "verdict": "ad", "confidence": 0.93, "reason": "affiliate deal roundup"})
                                } else {
                                    json!({"n": n, "verdict": "keep", "confidence": 0.9, "reason": "explainer"})
                                }
                            })
                            .collect();
                        format!("```json\n{}\n```", Value::Array(list))
                    } else if system.contains("You summarise articles") {
                        "Summary: Noise cancelling plays an inverse wave.".to_owned()
                    } else {
                        json!({"overview": "Gadgets were in the news.",
                               "themes": [{"title": "Audio", "items": [1], "summary": "How ANC works."}]})
                            .to_string()
                    };
                    Json(json!({"choices": [{"finish_reason": "stop", "message": {"content": reply}}],
                                "usage": {"prompt_tokens": 50, "completion_tokens": 20}}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn ai_triage_summaries_feedback_and_digests() {
    let prompts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let base = fake_llm(prompts.clone()).await;
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];

    // Not configured yet.
    let (_, s) = t
        .json(Method::GET, "/api/v1/ai/settings", &auth, Value::Null)
        .await;
    assert_eq!(s["effective"]["configured"], false);
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/entries/1/summary",
            &auth,
            Value::Null,
        )
        .await;
    assert!(status == StatusCode::NOT_FOUND || status == StatusCode::CONFLICT);

    // A thinking-only model is diagnosed by the connection test.
    let (status, s) = t
        .json(
            Method::PUT,
            "/api/v1/ai/settings",
            &auth,
            json!({"base_url": format!("{base}/v1/"), "triage_model": "thinker", "api_key": "sk-test"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{s}");
    assert_eq!(s["settings"]["api_key_set"], true);
    assert!(s["settings"].get("api_key").is_none());
    assert_eq!(s["effective"]["base_url"], format!("{base}/v1"));
    let (_, report) = t
        .json(Method::POST, "/api/v1/ai/test", &auth, Value::Null)
        .await;
    assert_eq!(report["ok"], false);
    assert!(report["problem"].as_str().unwrap().contains("thinking"));

    let (_, s) = t
        .json(
            Method::PUT,
            "/api/v1/ai/settings",
            &auth,
            json!({"triage_model": "small", "triage_mode": "hide"}),
        )
        .await;
    assert_eq!(s["effective"]["summary_model"], "small");
    let (_, report) = t
        .json(Method::POST, "/api/v1/ai/test", &auth, Value::Null)
        .await;
    assert_eq!(report["ok"], true, "{report}");
    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/ai/settings",
            &auth,
            json!({"triage_mode": "sometimes"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Thinking: off by default (asked of a local server), on when chosen.
    assert_eq!(s["settings"]["thinking"], "auto");
    assert_eq!(s["effective"]["thinking"], "off");
    let (_, s) = t
        .json(
            Method::PUT,
            "/api/v1/ai/settings",
            &auth,
            json!({"thinking": "on"}),
        )
        .await;
    assert_eq!(
        (&s["settings"]["thinking"], &s["effective"]["thinking"]),
        (&json!("on"), &json!("on"))
    );
    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/ai/settings",
            &auth,
            json!({"thinking": "maybe"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    t.json(
        Method::PUT,
        "/api/v1/ai/settings",
        &auth,
        json!({"thinking": "auto"}),
    )
    .await;

    // New entries get triaged: the deal post is hidden, the sponsored one is
    // caught without the model, the explainer stays.
    let (status, feed) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": format!("{base}/feed.xml")}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{feed}");
    let report = t.ai.triage_pass(1).await.unwrap();
    assert_eq!((report.classified, report.hidden), (3, 2));
    let (_, visible) = t
        .json(Method::GET, "/api/v1/entries", &auth, Value::Null)
        .await;
    assert_eq!(visible["total"], 1);
    let kept = &visible["entries"][0];
    assert_eq!(kept["ai"]["verdict"], "keep");
    let (_, bin) = t
        .json(
            Method::GET,
            "/api/v1/entries?filtered=true",
            &auth,
            Value::Null,
        )
        .await;
    let reasons: Vec<&str> = bin["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["filtered_reason"].as_str().unwrap())
        .collect();
    assert!(
        reasons.contains(&"AI: Ad (affiliate deal roundup)"),
        "{reasons:?}"
    );
    assert!(reasons.contains(&"AI: Ad (Labelled as sponsored)"));
    // Only the two entries without a sponsorship label went to the model
    // (one pass; the other three prompts are the connection tests, the
    // thinker's asked twice: with its reply pre-filled the second time).
    assert_eq!(
        prompts
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.contains("Entries:"))
            .count(),
        4
    );

    // Rescuing the deal post teaches the model about this feed.
    let deal = bin["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["title"] == "Best headphone deals this week")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let (_, rescued) = t
        .json(
            Method::POST,
            &format!("/api/v1/entries/{deal}/rescue"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(rescued["ai"]["verdict"], "keep");
    let examples = t
        .store
        .feedback_examples(feed["id"].as_i64().unwrap(), 5)
        .await
        .unwrap();
    assert_eq!(examples[0].verdict, "keep");
    let (status, _) = t
        .json(
            Method::POST,
            &format!("/api/v1/entries/{deal}/feedback"),
            &auth,
            json!({"verdict": "maybe"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Summaries on demand.
    let id = kept["id"].as_i64().unwrap();
    let (status, summarised) = t
        .json(
            Method::POST,
            &format!("/api/v1/entries/{id}/summary"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{summarised}");
    assert_eq!(
        summarised["summary"],
        "Noise cancelling plays an inverse wave."
    );

    // The old digest routes still work (deprecated): a channel digest
    // becomes digest mode on that channel.
    let (status, digest) = t
        .json(
            Method::POST,
            "/api/v1/digests",
            &auth,
            json!({"name": "Gadgets", "scope": "channel", "channel_id": feed["id"], "hour": 7, "utc_offset_minutes": -360}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{digest}");
    assert_eq!(digest["deprecated"], true);
    assert_eq!(digest["migrated_to"]["type"], "channel_digest");
    assert!(
        digest["next_run_at"]
            .as_str()
            .unwrap()
            .ends_with("T13:00:00.000Z")
    );
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/digests",
            &auth,
            json!({"name": "Bad", "scope": "channel"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let feed_id = feed["id"].as_i64().unwrap();
    let written = t.ai.run_channel_digest(1, feed_id).await.unwrap();
    assert_eq!(written.len(), 1);
    let entry = &written[0];
    // The rescued deal post and the explainer.
    assert!(entry.title.contains("digest (2 posts)"), "{}", entry.title);
    assert!(entry.content.contains("Gadgets were in the news."));
    // The model put one post in a topic; the other isn't dropped.
    assert!(entry.content.contains("<h3>Audio</h3>"));
    assert!(entry.content.contains("<h3>Other posts</h3>"));
    // The post's own summary and link, put there by Sluice.
    assert!(
        entry
            .content
            .contains("Noise cancelling plays an inverse wave.")
    );
    assert!(entry.content.contains("https://gadgets.example/anc"));
    let (_, feeds) = t
        .json(Method::GET, "/api/v1/channels", &auth, Value::Null)
        .await;
    let channel = feeds["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == feed["id"])
        .unwrap()
        .clone();
    // The covered post doesn't count as unread; the digest does.
    assert_eq!(channel["unread_count"], 1, "{channel}");
    assert_eq!(channel["digest"]["enabled"], true);
    let (_, usage) = t
        .json(Method::GET, "/api/v1/ai/usage", &auth, Value::Null)
        .await;
    assert!(usage["days"][0]["calls"].as_i64().unwrap() >= 5);
}

#[tokio::test]
async fn native_api_allows_web_view_origins() {
    let t = TestApp::new().await;
    let (status, _) = t
        .send(
            Method::OPTIONS,
            "/api/v1/entries/state",
            &[
                ("origin", "tauri://localhost"),
                ("access-control-request-method", "POST"),
            ],
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let req = Request::builder()
        .uri("/api/v1/me")
        .header("origin", "http://tauri.localhost")
        .body(Body::empty())
        .unwrap();
    let res = t.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(res.headers()["access-control-allow-origin"], "*");

    // Apps probe the health check before signing in.
    let req = Request::builder()
        .uri("/healthz")
        .header("origin", "tauri://localhost")
        .body(Body::empty())
        .unwrap();
    let res = t.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["access-control-allow-origin"], "*");
}

const PNG_ICON: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x10\0\0\0\x10sluice";
const GIF_LOGO: &[u8] = b"GIF89a\x01\0\x01\0logo";

fn rss_for(site: &str, image: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><rss version="2.0"><channel>
<title>Lathe Notes</title><link>{site}</link>{image}
<item><title>Bowl gouges</title><link>{site}1</link><guid>{site}1</guid>
  <pubDate>Mon, 14 Dec 2026 10:00:00 GMT</pubDate><description>Sharpen often</description></item>
</channel></rss>"#
    )
}

/// A site whose home page links to its icon, one whose only candidates
/// are too large or not images, and one whose feed names its own logo.
async fn icon_site() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let rss = |path: &str, image: &str| {
        let body = rss_for(&format!("{base}{path}"), image);
        get(move || async move { ([(header::CONTENT_TYPE, "application/rss+xml")], body) })
    };
    let app = Router::new()
        .route("/a/feed.xml", rss("/a/", ""))
        .route(
            "/a/",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html")],
                    r#"<html><head><link rel="shortcut icon" href="/missing.ico">
                    <link rel="icon" sizes="32x32" href="/static/icon.png"></head></html>"#,
                )
            }),
        )
        .route(
            "/static/icon.png",
            get(|| async { ([(header::CONTENT_TYPE, "image/png")], PNG_ICON) }),
        )
        .route("/b/feed.xml", rss("/b/", ""))
        .route(
            "/b/",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html")],
                    r#"<html><head><link rel="icon" href="/big.png"></head></html>"#,
                )
            }),
        )
        .route(
            "/big.png",
            get(|| async {
                let mut big = PNG_ICON.to_vec();
                big.resize(300 * 1024, 0);
                ([(header::CONTENT_TYPE, "image/png")], big)
            }),
        )
        // Some sites answer every path with a page.
        .route(
            "/favicon.ico",
            get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<html>home</html>") }),
        )
        .route(
            "/c/feed.xml",
            rss(
                "/c/",
                "<image><url>/static/logo.gif</url><title>Lathe</title><link>/c/</link></image>",
            ),
        )
        .route(
            "/static/logo.gif",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/octet-stream")],
                    GIF_LOGO,
                )
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

#[tokio::test]
async fn feed_icons_are_found_stored_and_served() {
    let base = icon_site().await;
    let t = TestApp::new().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];

    // Subscribing looks for the icon in the background.
    let (status, feed) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": format!("{base}/a/feed.xml")}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{feed}");
    let feed_id = feed["id"].as_i64().unwrap();
    let mut icon_id = None;
    for _ in 0..100 {
        let (_, f) = t
            .json(
                Method::GET,
                &format!("/api/v1/channels/{feed_id}"),
                &auth,
                Value::Null,
            )
            .await;
        if let Some(id) = f["icon_id"].as_i64() {
            icon_id = Some(id);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let icon_id = icon_id.expect("icon found after subscribing");

    // Served without a token, cacheable for good.
    let res = t
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/icons/{icon_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        res.headers()[header::CACHE_CONTROL],
        "public, max-age=604800, immutable"
    );
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(&bytes[..], PNG_ICON);
    let (status, _) = t
        .send(Method::GET, "/api/v1/icons/999", &[], Body::empty())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The sync feed objects carry it too.
    let (_, sync) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    assert_eq!(sync["channels"][0]["icon_id"], icon_id);

    // Miniflux format.
    let (_, key) = t
        .json(Method::POST, "/api/v1/tokens", &auth, json!({"name": "mf"}))
        .await;
    let key = key["token"].as_str().unwrap().to_owned();
    let mf = [("x-auth-token", key.as_str())];
    let (status, icon) = t
        .send(
            Method::GET,
            &format!("/v1/feeds/{feed_id}/icon"),
            &mf,
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{icon}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(PNG_ICON);
    assert_eq!(icon["id"], icon_id);
    assert_eq!(icon["mime_type"], "image/png");
    assert_eq!(icon["data"], format!("image/png;base64,{encoded}"));
    let (_, same) = t
        .send(
            Method::GET,
            &format!("/v1/icons/{icon_id}"),
            &mf,
            Body::empty(),
        )
        .await;
    assert_eq!(same, icon);
    let (_, mf_feed) = t
        .send(
            Method::GET,
            &format!("/v1/feeds/{feed_id}"),
            &mf,
            Body::empty(),
        )
        .await;
    assert_eq!(mf_feed["icon"]["icon_id"], icon_id);
    assert_eq!(mf_feed["icon"]["feed_id"], feed_id);

    // Added without fetching, then refreshed: the refresh finds the icon
    // before answering. B has only an oversized icon and an HTML favicon;
    // C names its logo in the feed, served with a generic type.
    let opml = format!(
        r#"<?xml version="1.0"?><opml version="2.0"><body>
        <outline type="rss" text="B" xmlUrl="{base}/b/feed.xml"/>
        <outline type="rss" text="C" xmlUrl="{base}/c/feed.xml"/>
        </body></opml>"#
    );
    let (status, report) = t
        .send(Method::POST, "/api/v1/opml", &auth, Body::from(opml))
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let (_, list) = t
        .json(Method::GET, "/api/v1/channels", &auth, Value::Null)
        .await;
    let id_of = |text: &str| {
        list["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["url"].as_str().unwrap().contains(text))
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let (b, c) = (id_of("/b/"), id_of("/c/"));

    let (_, result) = t
        .json(
            Method::POST,
            &format!("/api/v1/channels/{b}/refresh"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(result["result"], "updated", "{result}");
    let (_, feed_b) = t
        .json(
            Method::GET,
            &format!("/api/v1/channels/{b}"),
            &auth,
            Value::Null,
        )
        .await;
    assert!(feed_b["icon_id"].is_null(), "{feed_b}");
    assert!(
        feed_b["last_error"].is_null(),
        "icon failures don't touch the feed"
    );
    let uid = t.store.user_by_username("kyle").await.unwrap().unwrap().id;
    let stored = t.store.channel(uid, b).await.unwrap();
    assert!(stored.icon_checked_at.is_some());

    let (_, result) = t
        .json(
            Method::POST,
            &format!("/api/v1/channels/{c}/refresh"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(result["result"], "updated", "{result}");
    let (_, feed_c) = t
        .json(
            Method::GET,
            &format!("/api/v1/channels/{c}"),
            &auth,
            Value::Null,
        )
        .await;
    let logo_id = feed_c["icon_id"].as_i64().expect("logo from the feed");
    assert_ne!(logo_id, icon_id);
    let logo = t.store.icon(logo_id).await.unwrap();
    assert_eq!(logo.mime_type, "image/gif");
    assert_eq!(logo.data, GIF_LOGO);
}

#[tokio::test]
async fn change_password_keeps_this_device_and_signs_out_others() {
    let t = TestApp::new().await;
    let this = format!("Bearer {}", t.token().await);
    let other = format!("Bearer {}", t.token().await);
    let auth = [("authorization", this.as_str())];

    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/me/password",
            &auth,
            json!({"current_password": "wrong one", "new_password": "a new password"}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/me/password",
            &auth,
            json!({"current_password": PASSWORD, "new_password": "short"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/me/password",
            &auth,
            json!({"current_password": PASSWORD, "new_password": "a new password"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["signed_out_devices"], 1);

    let (status, _) = t
        .send(Method::GET, "/api/v1/me", &auth, Body::empty())
        .await;
    assert_eq!(status, StatusCode::OK, "this device stays signed in");
    let (status, _) = t
        .send(
            Method::GET,
            "/api/v1/me",
            &[("authorization", other.as_str())],
            Body::empty(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "other devices are signed out"
    );

    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/auth/login",
            &[],
            json!({"username": "kyle", "password": PASSWORD}),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/auth/login",
            &[],
            json!({"username": "kyle", "password": "a new password"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
}

/// Feeds and channels on the native API: CRUD, memberships with per-Feed
/// settings, the last-Feed rule and what sync reports.
#[tokio::test]
async fn native_feeds_channels_and_memberships() {
    let t = TestApp::new().await;
    let feed_url = feed_server().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];

    // A new user starts with one Feed.
    let (_, list) = t
        .json(Method::GET, "/api/v1/feeds", &auth, Value::Null)
        .await;
    let feeds = list["feeds"].as_array().unwrap();
    assert_eq!(feeds.len(), 1);
    let default_id = feeds[0]["id"].as_i64().unwrap();
    assert_eq!(
        (
            feeds[0]["title"].as_str(),
            feeds[0]["use_proportions"].as_bool(),
            feeds[0]["order"].as_str(),
            feeds[0]["allow_quantity_overflow"].as_bool(),
        ),
        (
            Some(sluice_store::DEFAULT_FEED),
            Some(true),
            Some("diverse"),
            Some(true)
        )
    );

    let (status, tech) = t
        .json(
            Method::POST,
            "/api/v1/feeds",
            &auth,
            json!({"title": "Tech", "order": "chronological", "use_proportions": false}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{tech}");
    assert_eq!(
        (tech["order"].as_str(), tech["position"].as_i64()),
        (Some("chronological"), Some(1))
    );
    let tech_id = tech["id"].as_i64().unwrap();
    let (_, morning) = t
        .json(
            Method::POST,
            "/api/v1/feeds",
            &auth,
            json!({"title": "Morning"}),
        )
        .await;
    let morning_id = morning["id"].as_i64().unwrap();
    for (body, why) in [
        (json!({"title": "tech"}), "duplicate title"),
        (json!({"title": "  "}), "empty title"),
        (json!({"title": "X", "order": "random"}), "bad order"),
        (json!({}), "no title"),
    ] {
        let (status, _) = t.json(Method::POST, "/api/v1/feeds", &auth, body).await;
        assert!(status.is_client_error(), "{why}: {status}");
    }
    let (status, renamed) = t
        .json(
            Method::PATCH,
            &format!("/api/v1/feeds/{morning_id}"),
            &auth,
            json!({"title": "Mornings", "allow_quantity_overflow": false, "order": "strictly_diverse"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(
        (
            renamed["title"].as_str(),
            renamed["allow_quantity_overflow"].as_bool(),
            renamed["order"].as_str()
        ),
        (Some("Mornings"), Some(false), Some("strictly_diverse"))
    );

    // One channel in two Feeds with different weights.
    let (status, channel) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": feed_url, "feed_ids": [tech_id, morning_id]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{channel}");
    let channel_id = channel["id"].as_i64().unwrap();
    assert_eq!(channel["feed_ids"], json!([tech_id, morning_id]));
    let (_, cursor) = t
        .json(Method::GET, "/api/v1/sync?since=0", &auth, Value::Null)
        .await;
    let cursor = cursor["cursor"].as_i64().unwrap();

    let (status, m) = t
        .json(
            Method::PUT,
            &format!("/api/v1/feeds/{tech_id}/channels/{channel_id}"),
            &auth,
            json!({"weight": 3.0, "ai_triage": "hide"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{m}");
    assert_eq!(
        m,
        json!({"feed_id": tech_id, "channel_id": channel_id, "weight": 3.0, "ai_triage": "hide", "position": 0})
    );
    let (_, m) = t
        .json(
            Method::PUT,
            &format!("/api/v1/feeds/{morning_id}/channels/{channel_id}"),
            &auth,
            json!({"weight": 0.5}),
        )
        .await;
    assert_eq!(
        (m["weight"].as_f64(), m["ai_triage"].clone()),
        (Some(0.5), Value::Null)
    );
    for body in [
        json!({"weight": 0}),
        json!({"weight": -1}),
        json!({"ai_triage": "maybe"}),
    ] {
        let (status, _) = t
            .json(
                Method::PUT,
                &format!("/api/v1/feeds/{tech_id}/channels/{channel_id}"),
                &auth,
                body,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (_, members) = t
        .json(
            Method::GET,
            &format!("/api/v1/feeds/{tech_id}/channels"),
            &auth,
            Value::Null,
        )
        .await;
    let members = members["channels"].as_array().unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(
        (
            members[0]["weight"].as_f64(),
            members[0]["channel"]["title"].as_str()
        ),
        (Some(3.0), Some("Keyboard Weekly"))
    );

    // Entries by channel and by Feed.
    for q in [
        format!("channel_id={channel_id}"),
        format!("feed_id={tech_id}"),
    ] {
        let (_, found) = t
            .json(
                Method::GET,
                &format!("/api/v1/entries?{q}"),
                &auth,
                Value::Null,
            )
            .await;
        assert_eq!(found["total"], 3, "{q}");
        assert_eq!(found["entries"][0]["channel_id"], channel_id);
    }
    let (_, none) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries?feed_id={default_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(none["total"], 0);

    // Sync carries the changed memberships.
    let (_, delta) = t
        .json(
            Method::GET,
            &format!("/api/v1/sync?since={cursor}"),
            &auth,
            Value::Null,
        )
        .await;
    let mut weights: Vec<(i64, f64)> = delta["memberships"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["feed_id"].as_i64().unwrap(),
                m["weight"].as_f64().unwrap(),
            )
        })
        .collect();
    weights.sort_by_key(|w| w.0);
    assert_eq!(weights, vec![(tech_id, 3.0), (morning_id, 0.5)]);
    let cursor = delta["cursor"].as_i64().unwrap();

    // Leaving a Feed keeps the channel; PATCH feed_ids sets the whole list.
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/feeds/{morning_id}/channels/{channel_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/feeds/{morning_id}/channels/{channel_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, ch) = t
        .json(
            Method::GET,
            &format!("/api/v1/channels/{channel_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(ch["feed_ids"], json!([tech_id]));
    let (status, ch) = t
        .json(
            Method::PATCH,
            &format!("/api/v1/channels/{channel_id}"),
            &auth,
            json!({"feed_ids": [default_id], "full_text": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ch}");
    assert_eq!(
        (ch["feed_ids"].clone(), ch["full_text"].as_bool()),
        (json!([default_id]), Some(true))
    );

    // Deleting a Feed keeps its channels; sync reports the deletions.
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/feeds/{tech_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, delta) = t
        .json(
            Method::GET,
            &format!("/api/v1/sync?since={cursor}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(delta["deleted"]["feeds"], json!([tech_id]));
    assert_eq!(
        delta["deleted"]["memberships"],
        json!([[tech_id, channel_id], [morning_id, channel_id]])
    );
    assert_eq!(delta["memberships"][0]["feed_id"], default_id);
    assert_eq!(delta["deleted"]["channels"], json!([]));
    assert_eq!(delta["channels"][0]["feed_ids"], json!([default_id]));

    // The last Feed can't be deleted.
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/feeds/{morning_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = t
        .json(
            Method::DELETE,
            &format!("/api/v1/feeds/{default_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, _) = t
        .json(Method::GET, "/api/v1/feeds/999999", &auth, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A Miniflux feed has one category: its home Feed, even when the channel
/// is in several Feeds.
#[tokio::test]
async fn miniflux_categories_with_multi_feed_channels() {
    let t = TestApp::new().await;
    let feed_url = feed_server().await;
    let header = basic("kyle", PASSWORD);
    let auth = [("authorization", header.as_str())];
    let bearer = format!("Bearer {}", t.token().await);
    let native = [("authorization", bearer.as_str())];

    let (_, a) = t
        .json(Method::POST, "/v1/categories", &auth, json!({"title": "A"}))
        .await;
    let (_, b) = t
        .json(Method::POST, "/v1/categories", &auth, json!({"title": "B"}))
        .await;
    let (a, b) = (a["id"].as_i64().unwrap(), b["id"].as_i64().unwrap());
    let (status, created) = t
        .json(
            Method::POST,
            "/v1/feeds",
            &auth,
            json!({"feed_url": feed_url, "category_id": a}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["feed_id"].as_i64().unwrap();
    // Also in B, natively: Miniflux still sees one category, A.
    t.json(
        Method::PUT,
        &format!("/api/v1/feeds/{b}/channels/{id}"),
        &native,
        json!({"weight": 2.0}),
    )
    .await;
    let category_of = |feed: &Value| feed["category"]["id"].as_i64().unwrap();
    let (_, feed) = t
        .json(Method::GET, &format!("/v1/feeds/{id}"), &auth, Value::Null)
        .await;
    assert_eq!(category_of(&feed), a);
    let count = |cats: &Value, id: i64| {
        let c = cats
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap();
        (
            c["feed_count"].as_i64().unwrap(),
            c["total_unread"].as_i64().unwrap(),
        )
    };
    let (_, cats) = t
        .json(
            Method::GET,
            "/v1/categories?counts=true",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!((count(&cats, a), count(&cats, b)), ((1, 3), (0, 0)));
    let (_, in_b) = t
        .json(
            Method::GET,
            &format!("/v1/categories/{b}/entries"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(in_b["total"], 0);
    let (_, in_a) = t
        .json(
            Method::GET,
            &format!("/v1/categories/{a}/feeds"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(in_a.as_array().unwrap().len(), 1);

    // Changing the category moves the home membership; B stays.
    let (status, _) = t
        .json(
            Method::PUT,
            &format!("/v1/feeds/{id}"),
            &auth,
            json!({"category_id": b}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, ch) = t
        .json(
            Method::GET,
            &format!("/api/v1/channels/{id}"),
            &native,
            Value::Null,
        )
        .await;
    assert_eq!(ch["feed_ids"], json!([b]));
    let (_, members) = t
        .json(
            Method::GET,
            &format!("/api/v1/feeds/{b}/channels"),
            &native,
            Value::Null,
        )
        .await;
    assert_eq!(members["channels"][0]["weight"], 2.0, "settings in B kept");
    let (_, entries) = t
        .json(
            Method::GET,
            &format!("/v1/entries?category_id={b}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(entries["total"], 3);
    let (status, _) = t
        .json(
            Method::PUT,
            &format!("/v1/categories/{b}/mark-all-as-read"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, counters) = t
        .json(Method::GET, "/v1/feeds/counters", &auth, Value::Null)
        .await;
    assert_eq!(counters["reads"][id.to_string()], 3);

    // A channel in no Feed shows under the first category.
    t.json(
        Method::PATCH,
        &format!("/api/v1/channels/{id}"),
        &native,
        json!({"feed_ids": []}),
    )
    .await;
    let (_, cats) = t
        .json(Method::GET, "/v1/categories", &auth, Value::Null)
        .await;
    let first = cats[0]["id"].as_i64().unwrap();
    let (_, feed) = t
        .json(Method::GET, &format!("/v1/feeds/{id}"), &auth, Value::Null)
        .await;
    assert_eq!(category_of(&feed), first);

    // Without a category, a new feed goes into the first category.
    let (_, other) = t
        .json(
            Method::POST,
            "/v1/feeds",
            &auth,
            json!({"feed_url": format!("{feed_url}?2")}),
        )
        .await;
    let other = other["feed_id"].as_i64().unwrap();
    let (_, ch) = t
        .json(
            Method::GET,
            &format!("/api/v1/channels/{other}"),
            &native,
            Value::Null,
        )
        .await;
    assert_eq!(ch["feed_ids"], json!([first]));

    // Deleting categories keeps the feeds; the last one can't go.
    for c in cats.as_array().unwrap().iter().skip(1) {
        let (status, _) = t
            .json(
                Method::DELETE,
                &format!("/v1/categories/{}", c["id"]),
                &auth,
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (status, _) = t
        .json(
            Method::DELETE,
            &format!("/v1/categories/{first}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, feeds) = t.json(Method::GET, "/v1/feeds", &auth, Value::Null).await;
    assert_eq!(feeds.as_array().unwrap().len(), 2);
    assert!(
        feeds
            .as_array()
            .unwrap()
            .iter()
            .all(|f| category_of(f) == first)
    );
}

/// Google Reader labels are Feeds: a channel can carry several.
#[tokio::test]
async fn google_reader_labels_are_feeds() {
    let t = TestApp::new().await;
    let feed_url = feed_server().await;
    let header = format!("GoogleLogin auth={}", t.token().await);
    let auth = ("authorization", header.as_str());
    let ct = ("content-type", "application/x-www-form-urlencoded");
    let bearer = format!("Bearer {}", t.token().await);
    let native = [("authorization", bearer.as_str())];
    let edit = |fields: Vec<(&'static str, String)>| {
        let fields: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        form(&fields)
    };

    let stream = format!("feed/{feed_url}");
    let (status, _) = t
        .send(
            Method::POST,
            "/reader/api/0/subscription/edit",
            &[auth, ct],
            edit(vec![
                ("ac", "subscribe".into()),
                ("s", stream.clone()),
                ("a", "user/-/label/Tech".into()),
            ]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = t
        .send(
            Method::POST,
            "/reader/api/0/subscription/edit",
            &[auth, ct],
            edit(vec![
                ("ac", "edit".into()),
                ("s", stream.clone()),
                ("a", "user/-/label/Morning".into()),
            ]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let labels = |subs: &Value| -> Vec<String> {
        let mut l: Vec<String> = subs["subscriptions"][0]["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["label"].as_str().unwrap().to_owned())
            .collect();
        l.sort();
        l
    };
    let (_, subs) = t
        .send(
            Method::GET,
            "/reader/api/0/subscription/list?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    assert_eq!(labels(&subs), ["Morning", "Tech"]);
    let (_, feeds) = t
        .json(Method::GET, "/api/v1/feeds", &native, Value::Null)
        .await;
    let titles: Vec<&str> = feeds["feeds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["title"].as_str().unwrap())
        .collect();
    assert!(titles.contains(&"Tech") && titles.contains(&"Morning"));

    // Both labels count the channel's unread entries; items carry both.
    let (_, counts) = t
        .send(
            Method::GET,
            "/reader/api/0/unread-count?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    for label in ["user/-/label/Tech", "user/-/label/Morning"] {
        let c = counts["unreadcounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == label)
            .unwrap();
        assert_eq!(c["count"], 3, "{label}");
    }
    let (_, items) = t
        .send(
            Method::GET,
            "/reader/api/0/stream/contents/user/-/label/Morning?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    let items = items["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let cats = items[0]["categories"].as_array().unwrap();
    assert!(
        cats.contains(&json!("user/-/label/Tech")) && cats.contains(&json!("user/-/label/Morning"))
    );

    // Removing a label takes the channel out of that Feed only.
    let (status, _) = t
        .send(
            Method::POST,
            "/reader/api/0/subscription/edit",
            &[auth, ct],
            edit(vec![
                ("ac", "edit".into()),
                ("s", stream.clone()),
                ("r", "user/-/label/Tech".into()),
            ]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, subs) = t
        .send(
            Method::GET,
            "/reader/api/0/subscription/list?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    assert_eq!(labels(&subs), ["Morning"]);

    // Marking a label read covers its channels.
    let (status, _) = t
        .send(
            Method::POST,
            "/reader/api/0/mark-all-as-read",
            &[auth, ct],
            edit(vec![("s", "user/-/label/Morning".into())]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, unread) = t
        .json(
            Method::GET,
            "/api/v1/entries?status=unread",
            &native,
            Value::Null,
        )
        .await;
    assert_eq!(unread["total"], 0);

    // Renaming and deleting labels act on Feeds; the channel stays.
    let (status, _) = t
        .send(
            Method::POST,
            "/reader/api/0/rename-tag",
            &[auth, ct],
            edit(vec![
                ("s", "user/-/label/Morning".into()),
                ("dest", "user/-/label/Daily".into()),
            ]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = t
        .send(
            Method::POST,
            "/reader/api/0/disable-tag",
            &[auth, ct],
            edit(vec![("s", "user/-/label/Daily".into())]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, subs) = t
        .send(
            Method::GET,
            "/reader/api/0/subscription/list?output=json",
            &[auth],
            Body::empty(),
        )
        .await;
    assert_eq!(subs["subscriptions"].as_array().unwrap().len(), 1);
    assert_eq!(labels(&subs), Vec::<String>::new());
}
