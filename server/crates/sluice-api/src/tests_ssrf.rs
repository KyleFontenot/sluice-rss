//! The SSRF guard as clients see it: addresses inside the server's network
//! are refused with a clear message, in lookups, previews, subscriptions,
//! a channel's last error and AI settings.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;
use serde_json::{Value, json};
use sluice_net::{BLOCKED_MESSAGE, FetchPolicy};

use crate::tests::{PASSWORD, RSS, TestApp, feed_server};

async fn token_for(t: &TestApp, username: &str) -> String {
    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/auth/login",
            &[],
            json!({"username": username, "password": PASSWORD, "device_name": "test"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    format!("Bearer {}", body["token"].as_str().unwrap())
}

fn says_blocked(body: &Value) -> bool {
    body.to_string().contains(BLOCKED_MESSAGE)
}

#[tokio::test]
async fn subscribing_to_a_loopback_address_is_refused() {
    // The guard as deployed: nothing allowlisted.
    let t = TestApp::with_fetch_policy(FetchPolicy::strict()).await;
    let bearer = token_for(&t, "kyle").await;
    let auth = [("authorization", bearer.as_str())];
    // A live feed on 127.0.0.1: it would subscribe fine if it were reached.
    let feed_url = feed_server().await;

    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": feed_url}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(says_blocked(&body), "{body}");
    // The message names no address.
    assert!(!body.to_string().contains("127.0.0.1"), "{body}");

    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/channels/preview",
            &auth,
            json!({"input": feed_url}),
        )
        .await;
    assert!(status.is_client_error(), "{status} {body}");
    assert!(says_blocked(&body), "{body}");

    // Other private ranges and names, through the Miniflux-style endpoint too.
    for url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]:9/feed",
        "http://10.1.2.3/feed",
        "http://localhost:9/feed",
    ] {
        let (status, body) = t
            .json(Method::POST, "/api/v1/channels", &auth, json!({"url": url}))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}: {body}");
        assert!(says_blocked(&body), "{url}: {body}");
    }

    let (_, channels) = t
        .json(Method::GET, "/api/v1/channels", &auth, Value::Null)
        .await;
    assert_eq!(channels["channels"], json!([]), "{channels}");
}

/// Serves a feed at `/feed.xml` until `redirect` is set, then redirects it
/// to the cloud metadata address (as a site that turns hostile might).
async fn turncoat_server(redirect: Arc<AtomicBool>) -> String {
    let app = Router::new().route(
        "/feed.xml",
        get(move || {
            let redirect = Arc::clone(&redirect);
            async move {
                if redirect.load(Ordering::SeqCst) {
                    Redirect::temporary("http://169.254.169.254/latest/meta-data/").into_response()
                } else {
                    ([(header::CONTENT_TYPE, "application/rss+xml")], RSS).into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/feed.xml")
}

#[tokio::test]
async fn a_redirect_into_the_network_is_the_channels_last_error() {
    // Loopback allowlisted (where the test servers live); nothing else.
    let t = TestApp::new().await;
    let bearer = token_for(&t, "kyle").await;
    let auth = [("authorization", bearer.as_str())];
    let redirect = Arc::new(AtomicBool::new(false));
    let url = turncoat_server(Arc::clone(&redirect)).await;

    let (status, channel) = t
        .json(Method::POST, "/api/v1/channels", &auth, json!({"url": url}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{channel}");
    let id = channel["id"].as_i64().unwrap();

    redirect.store(true, Ordering::SeqCst);
    t.json(
        Method::POST,
        &format!("/api/v1/channels/{id}/refresh"),
        &auth,
        Value::Null,
    )
    .await;
    let (_, channel) = t
        .json(
            Method::GET,
            &format!("/api/v1/channels/{id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(channel["last_error"], BLOCKED_MESSAGE, "{channel}");

    // A new subscription that redirects there is refused outright.
    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"url": url.replace("/feed.xml", "/feed.xml?again")}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(says_blocked(&body), "{body}");
}

#[tokio::test]
async fn page_watch_preview_is_refused() {
    let t = TestApp::with_fetch_policy(FetchPolicy::strict()).await;
    let bearer = token_for(&t, "kyle").await;
    let auth = [("authorization", bearer.as_str())];
    let (status, body) = t
        .json(
            Method::POST,
            "/api/v1/events/preview",
            &auth,
            json!({"type": "page_watch", "config": {"url": "http://192.168.1.1/"}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(says_blocked(&body), "{body}");
}

#[tokio::test]
async fn only_admins_may_point_ai_at_a_private_address() {
    let t = TestApp::with_fetch_policy(FetchPolicy::strict()).await;
    let hash = sluice_core::auth::hash_password(PASSWORD).unwrap();
    t.store.create_user("guest", &hash, false).await.unwrap();
    let base = crate::tests::fake_llm(Arc::default()).await;
    let settings = json!({"base_url": format!("{base}/v1"), "triage_model": "small"});

    // A regular user's own endpoint on 127.0.0.1: refused.
    let guest = token_for(&t, "guest").await;
    let auth = [("authorization", guest.as_str())];
    let (status, _) = t
        .json(Method::PUT, "/api/v1/ai/settings", &auth, settings.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, report) = t
        .json(Method::POST, "/api/v1/ai/test", &auth, Value::Null)
        .await;
    assert_eq!(report["ok"], false, "{report}");
    assert!(says_blocked(&report), "{report}");

    // The admin's (like a local model at host.containers.internal): works.
    let admin = token_for(&t, "kyle").await;
    let auth = [("authorization", admin.as_str())];
    t.json(Method::PUT, "/api/v1/ai/settings", &auth, settings)
        .await;
    let (_, report) = t
        .json(Method::POST, "/api/v1/ai/test", &auth, Value::Null)
        .await;
    assert_eq!(report["ok"], true, "{report}");
}
