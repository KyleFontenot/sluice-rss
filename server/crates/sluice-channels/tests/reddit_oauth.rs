//! Reddit app-only OAuth against a local fake of Reddit's token endpoint and
//! OAuth API (the real one needs a registered client id).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use sluice_channels::{
    ChannelConfig, ChannelSpec, FetchOptions, FetchState, RedditAuth, RedditConfig, RedditSort,
    RedditTarget, fetch_with,
};

#[derive(Default)]
struct Fake {
    tokens_issued: AtomicUsize,
    listings: AtomicUsize,
    /// Answer the next listing with 401 (an expired token).
    expire_next: AtomicUsize,
    /// Refuse the client id.
    refuse: AtomicUsize,
    last_token_body: std::sync::Mutex<String>,
    last_query: std::sync::Mutex<String>,
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

async fn token(
    State(fake): State<Arc<Fake>>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    // Basic base64("my-client-id:")
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if fake.refuse.load(Ordering::SeqCst) > 0 || auth != "Basic bXktY2xpZW50LWlkOg==" {
        return (
            StatusCode::UNAUTHORIZED,
            "{\"message\": \"Unauthorized\"}".to_owned(),
        );
    }
    *fake.last_token_body.lock().unwrap() = body;
    let n = fake.tokens_issued.fetch_add(1, Ordering::SeqCst) + 1;
    (
        StatusCode::OK,
        format!(
            r#"{{"access_token": "tok{n}", "token_type": "bearer", "expires_in": 86400, "scope": "*"}}"#
        ),
    )
}

async fn listing(State(fake): State<Arc<Fake>>, headers: HeaderMap, uri: Uri) -> impl IntoResponse {
    *fake.last_query.lock().unwrap() = uri.to_string();
    let expected = format!("bearer tok{}", fake.tokens_issued.load(Ordering::SeqCst));
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !auth.eq_ignore_ascii_case(&expected) {
        return (StatusCode::UNAUTHORIZED, String::new());
    }
    if fake.expire_next.swap(0, Ordering::SeqCst) > 0 {
        return (StatusCode::UNAUTHORIZED, String::new());
    }
    fake.listings.fetch_add(1, Ordering::SeqCst);
    (StatusCode::OK, fixture("reddit_listing.json"))
}

async fn serve(fake: Arc<Fake>) -> String {
    let app = Router::new()
        .route("/api/v1/access_token", post(token))
        .route("/r/woodworking/{sort}", get(listing))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn spec(min_score: Option<i64>) -> ChannelSpec {
    ChannelSpec::new(ChannelConfig::Reddit(RedditConfig {
        target: RedditTarget::Subreddit {
            name: "woodworking".into(),
        },
        sort: RedditSort::Hot,
        min_score,
        broker: None,
        limit: None,
        timeframe: None,
        interval_hours: None,
    }))
}

#[tokio::test]
async fn token_is_fetched_cached_and_renewed() {
    let fake = Arc::new(Fake::default());
    let base = serve(fake.clone()).await;
    let auth = RedditAuth::new("my-client-id", "sluice-device-0123456789")
        .with_endpoints(format!("{base}/api/v1/access_token"), base.clone());
    let http = sluice_channels::client(&sluice_net::FetchPolicy::unrestricted());
    let options = FetchOptions {
        reddit: Some(&auth),
        ..FetchOptions::default()
    };

    let out = fetch_with(&spec(None), &http, &FetchState::default(), &options)
        .await
        .unwrap();
    assert_eq!(out.posts.len(), 3);
    assert_eq!(out.posts[0].engagement, Some(4821.0));
    let body = fake.last_token_body.lock().unwrap().clone();
    assert!(
        body.contains("grant_type=https%3A%2F%2Foauth.reddit.com%2Fgrants%2Finstalled_client")
            && body.contains("device_id=sluice-device-0123456789"),
        "{body}"
    );
    assert_eq!(
        fake.last_query.lock().unwrap().as_str(),
        "/r/woodworking/hot?limit=100&raw_json=1"
    );

    // The token is reused.
    let out = fetch_with(&spec(Some(500)), &http, &FetchState::default(), &options)
        .await
        .unwrap();
    assert_eq!(out.posts.len(), 2);
    assert_eq!(fake.tokens_issued.load(Ordering::SeqCst), 1);
    assert_eq!(
        fake.last_query.lock().unwrap().as_str(),
        "/r/woodworking/top?limit=100&raw_json=1&t=week"
    );

    // A 401 on the listing drops the token and retries once with a new one.
    fake.expire_next.store(1, Ordering::SeqCst);
    let out = fetch_with(&spec(None), &http, &FetchState::default(), &options)
        .await
        .unwrap();
    assert_eq!(out.posts.len(), 3);
    assert_eq!(fake.tokens_issued.load(Ordering::SeqCst), 2);
    assert_eq!(fake.listings.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn refused_client_id_is_a_blocked_error() {
    let fake = Arc::new(Fake::default());
    fake.refuse.store(1, Ordering::SeqCst);
    let base = serve(fake.clone()).await;
    let auth = RedditAuth::new("my-client-id", "sluice-device-0123456789")
        .with_endpoints(format!("{base}/api/v1/access_token"), base.clone());
    let http = sluice_channels::client(&sluice_net::FetchPolicy::unrestricted());
    let err = fetch_with(
        &spec(None),
        &http,
        &FetchState::default(),
        &FetchOptions {
            reddit: Some(&auth),
            ..FetchOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(err.is_blocked(), "{err}");
    assert!(err.to_string().contains("client id"), "{err}");
}
