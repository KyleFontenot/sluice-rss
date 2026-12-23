//! Dashboard cards: update in place, the stream's `cards`, secrets kept
//! out of every API and the logs, integration keys.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{Method, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::{Value, json};
use sluice_store::{NewCard, NewEntry};

use crate::tests::{TestApp, basic, feed_server};

const SECRET_PATH: &str = "/private-0f9e8d7c6b5a/basic.ics";
const ICS: &str = include_str!("../../sluice-cards/tests/fixtures/recurring.ics");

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
}

/// Serves the calendar at a secret path; `ok` switches it to failing.
async fn ics_server(ok: Arc<Mutex<bool>>) -> String {
    let app = Router::new().route(
        SECRET_PATH,
        get(move || {
            let ok = *ok.lock().unwrap();
            async move {
                if ok {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/calendar")],
                        ICS,
                    )
                        .into_response()
                } else {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        [(header::CONTENT_TYPE, "text/plain")],
                        "down",
                    )
                        .into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}{SECRET_PATH}")
}

/// Collects log output in memory.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Logs;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn calendar_address_stays_secret() {
    let logs = Logs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let c = Ctx::new().await;
    let ok = Arc::new(Mutex::new(true));
    let url = ics_server(ok.clone()).await;
    let (status, channel) = c
        .call(
            Method::POST,
            "/api/v1/cards",
            json!({"type": "calendar", "config": {"hour": 0, "timezone": "America/Chicago", "days_ahead": 2},
                   "ics_url": url, "feed_ids": [1]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{channel}");
    let id = channel["id"].as_i64().unwrap();
    assert_eq!(channel["channel_type"], "calendar");
    assert_eq!(channel["config"]["ics_url_set"], true);
    assert_eq!(channel["config"]["ics_host"], "127.0.0.1");
    assert_eq!(channel["last_error"], Value::Null, "{channel}");
    assert_eq!(
        c.t.store.channel_secret(id).await.unwrap().as_deref(),
        Some(url.as_str())
    );

    // A wrong address is refused before anything is stored.
    let (status, _) = c
        .call(
            Method::POST,
            "/api/v1/cards",
            json!({"type": "calendar", "config": {}, "ics_url": "ftp://example.com/x.ics"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Changing settings keeps it; a failing refresh records an error
    // naming the host only.
    *ok.lock().unwrap() = false;
    let (status, changed) = c
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{id}"),
            json!({"config": {"days_ahead": 3, "ics_url_set": false}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["config"]["days_ahead"], 3);
    assert_eq!(changed["config"]["ics_url_set"], true);
    let error = changed["last_error"].as_str().unwrap_or_default();
    assert!(
        error.contains("127.0.0.1") && error.contains("500"),
        "{changed}"
    );

    // Nowhere in what the APIs return.
    let miniflux = basic("kyle", crate::tests::PASSWORD);
    let mut seen = Vec::new();
    for uri in [
        "/api/v1/channels",
        &format!("/api/v1/channels/{id}"),
        "/api/v1/sync?since=0",
        "/api/v1/entries",
        "/api/v1/feeds/1/stream",
        "/api/v1/opml",
    ] {
        seen.push(c.call(Method::GET, uri, Value::Null).await.1.to_string());
    }
    for uri in ["/v1/feeds", "/v1/entries"] {
        seen.push(
            c.t.json(
                Method::GET,
                uri,
                &[("authorization", miniflux.as_str())],
                Value::Null,
            )
            .await
            .1
            .to_string(),
        );
    }
    for body in &seen {
        assert!(!body.contains("private-0f9e8d7c6b5a"), "leaked: {body}");
    }
    // Nor in the logs.
    let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(logged.contains("card refresh failed"), "{logged}");
    assert!(
        !logged.contains("private-0f9e8d7c6b5a"),
        "leaked in logs: {logged}"
    );
}

fn card_entry(guid: &str, title: &str, html: &str) -> NewEntry {
    NewEntry {
        guid: guid.into(),
        url: "https://open-meteo.com/".into(),
        title: title.into(),
        content: html.into(),
        ..NewEntry::default()
    }
}

#[tokio::test]
async fn cards_update_in_place_and_head_the_first_page() {
    let c = Ctx::new().await;
    let store = &c.t.store;
    // A feed in Feed 1 next to a weather card channel.
    let feed_url = feed_server().await;
    let (status, _) = c
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"url": feed_url, "feed_ids": [1]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let weather = store
        .create_typed_channel(
            1,
            "sluice:card/weather/1,2",
            Some("Weather"),
            None,
            "weather",
            Some(r#"{"location":{"name":"X","lat":1,"lon":2}}"#),
        )
        .await
        .unwrap();
    store.add_to_feed(1, 1, weather.id).await.unwrap();
    let put = |guid: &'static str,
               card_type: &'static str,
               period: &'static str,
               html: &'static str,
               expires: &'static str,
               notable: bool| {
        let entry = card_entry(guid, guid, html);
        async move {
            store
                .store_card(
                    1,
                    weather.id,
                    &NewCard {
                        entry: &entry,
                        card_type,
                        period,
                        data: r#"{"current":{"temp":60}}"#,
                        expires_at: expires,
                        notable,
                    },
                )
                .await
                .unwrap()
        }
    };
    let (yesterday, new) = put(
        "weather:2026-12-21",
        "weather",
        "2026-12-21",
        "<p>old</p>",
        "2026-12-22T06:00:00.000Z",
        false,
    )
    .await;
    assert!(new);
    let (today, new) = put(
        "weather:today",
        "weather",
        "2099-01-01",
        "<p>61°</p>",
        "2099-01-02T06:00:00.000Z",
        false,
    )
    .await;
    assert!(new);

    // Read, then refreshed: same entry, new text, still read, changed_at moves.
    let (status, _) = c
        .call(
            Method::POST,
            "/api/v1/entries/state",
            json!({"ids": [today], "status": "read"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, before) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries/{today}"),
            Value::Null,
        )
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let (again, new) = put(
        "weather:today",
        "weather",
        "2099-01-01",
        "<p>64°</p>",
        "2099-01-02T06:00:00.000Z",
        false,
    )
    .await;
    assert_eq!((again, new), (today, false));
    let (_, after) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries/{today}"),
            Value::Null,
        )
        .await;
    assert_eq!(after["status"], "read");
    assert_eq!(after["content"], "<p>64°</p>");
    assert!(after["changed_at"].as_str() > before["changed_at"].as_str());
    assert_eq!(after["card"]["type"], "weather");
    assert_eq!(after["card"]["period"], "2099-01-01");
    assert_eq!(after["card"]["data"]["current"]["temp"], 60);
    // A notable update brings it back unread.
    put(
        "weather:today",
        "weather",
        "2099-01-01",
        "<p>Hail</p>",
        "2099-01-02T06:00:00.000Z",
        true,
    )
    .await;
    let (_, notable) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries/{today}"),
            Value::Null,
        )
        .await;
    assert_eq!(notable["status"], "unread");
    // Sync clients get the change.
    let (_, sync) = c
        .call(Method::GET, "/api/v1/sync?since=0", Value::Null)
        .await;
    assert!(
        sync["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == today && e["card"]["type"] == "weather")
    );

    // An alert, current too.
    let (alert, _) = put(
        "nws:KLIX.SV.W.0001",
        "weather_alert",
        "KLIX.SV.W.0001",
        "<p>Storm</p>",
        "2099-01-01T06:00:00.000Z",
        true,
    )
    .await;

    // The first page: current cards (alerts first) apart from the entries.
    let (status, page) = c
        .call(Method::GET, "/api/v1/feeds/1/stream?limit=2", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let cards: Vec<i64> = page["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(cards, vec![alert, today]);
    let entry_ids: Vec<i64> = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(entry_ids.len(), 2);
    assert!(
        !entry_ids.contains(&today)
            && !entry_ids.contains(&yesterday)
            && !entry_ids.contains(&alert)
    );
    // Later pages carry no cards; old cards never appear in the stream.
    let cursor = page["cursor"].as_str().unwrap();
    let (_, next) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/1/stream?limit=50&cursor={cursor}"),
            Value::Null,
        )
        .await;
    assert_eq!(next["cards"], json!([]));
    assert!(
        next["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["card"].is_null())
    );
    // ...but stay in the channel's plain list.
    let (_, listed) = c
        .call(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", weather.id),
            Value::Null,
        )
        .await;
    assert_eq!(listed["total"], 3);

    // An alert the source stopped listing ends.
    store
        .expire_cards(weather.id, "weather_alert", &[])
        .await
        .unwrap();
    let (_, page) = c
        .call(Method::GET, "/api/v1/feeds/1/stream", Value::Null)
        .await;
    let cards: Vec<i64> = page["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(cards, vec![today]);

    // A Feed of cards only.
    let (_, feed) = c
        .call(Method::POST, "/api/v1/feeds", json!({"title": "Dash"}))
        .await;
    let dash = feed["id"].as_i64().unwrap();
    store.add_to_feed(1, dash, weather.id).await.unwrap();
    let (status, page) = c
        .call(
            Method::GET,
            &format!("/api/v1/feeds/{dash}/stream"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["entries"], json!([]));
    assert_eq!(page["cards"].as_array().unwrap().len(), 1);
    // Weights of card channels are accepted by the preview and change nothing.
    let (status, _) = c
        .call(
            Method::POST,
            "/api/v1/feeds/1/preview",
            json!({"weights": {weather.id.to_string(): 3}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn card_requests_are_validated() {
    let c = Ctx::new().await;
    for (body, want) in [
        (
            json!({"type": "horoscope", "config": {}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"type": "weather", "config": {"location": {"name": "X", "lat": 91, "lon": 0}}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"type": "markets", "config": {"symbols": []}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"type": "calendar", "config": {}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"type": "scores", "config": {"teams": [{"league": "NFL", "team_id": "x1", "name": "X"}]}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"type": "weather", "config": {"location": {"name": "X", "lat": 1, "lon": 2}}, "weight": 0}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"type": "weather", "config": {"location": {"name": "X", "lat": 1, "lon": 2}}, "feed_ids": [99]}),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, answer) = c.call(Method::POST, "/api/v1/cards", body.clone()).await;
        assert_eq!(status, want, "{body} -> {answer}");
    }
    let (status, _) = c
        .call(Method::POST, "/api/v1/cards/geocode", json!({"q": "x"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn integration_keys_are_never_returned() {
    let c = Ctx::new().await;
    let (status, keys) = c
        .call(Method::GET, "/api/v1/cards/integrations", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        keys,
        json!({"finnhub_api_key_set": false, "alphavantage_api_key_set": false, "thesportsdb_api_key_set": false})
    );
    let (status, keys) = c
        .call(
            Method::PUT,
            "/api/v1/cards/integrations",
            json!({"finnhub_api_key": "abc123secretkey"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(keys["finnhub_api_key_set"], true);
    assert!(!keys.to_string().contains("abc123secretkey"));
    assert_eq!(
        c.t.store
            .integration(1, sluice_cards::FINNHUB_KEY)
            .await
            .unwrap()
            .as_deref(),
        Some("abc123secretkey")
    );
    let (status, _) = c
        .call(
            Method::PUT,
            "/api/v1/cards/integrations",
            json!({"alphavantage_api_key": "has spaces"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, keys) = c
        .call(
            Method::PUT,
            "/api/v1/cards/integrations",
            json!({"finnhub_api_key": null}),
        )
        .await;
    assert_eq!(keys["finnhub_api_key_set"], false);
}
