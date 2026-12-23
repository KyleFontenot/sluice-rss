//! Fetches one address the way event channels do and says what came back:
//! `cargo run -p sluice-events --example probe -- <url> [price|page]`.
//! For checking a store by hand; one request (two for Shopify).

use sluice_events::{Context, EventConfig, Keys};

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("usage: probe <url> [price|page|raw]");
    let mode = args.next().unwrap_or_else(|| "price".into());
    let http = sluice_events::client();
    if mode == "raw" {
        let got = sluice_events::http::get(
            http,
            &url,
            &sluice_events::http::Request {
                accept: "text/html",
                ..Default::default()
            },
        )
        .await;
        match got {
            Ok(g) => {
                let title = g
                    .body
                    .split("<title")
                    .nth(1)
                    .and_then(|t| t.split_once('>'))
                    .map(|(_, t)| t.split('<').next().unwrap_or("").trim().to_owned());
                println!(
                    "HTTP {} {} bytes, title {:?}, blocked: {:?}",
                    g.status,
                    g.body.len(),
                    title,
                    sluice_events::page::blocked_by(g.status, &g.body)
                );
                if let Ok(path) = std::env::var("PROBE_SAVE") {
                    std::fs::write(path, &g.body).expect("save");
                }
            }
            Err(e) => println!("error: {e}"),
        }
        return;
    }
    let config = EventConfig::from_parts(
        if mode == "page" {
            "page_watch"
        } else {
            "price"
        },
        serde_json::json!({ "url": url }),
    )
    .and_then(EventConfig::validated)
    .expect("config");
    let keys = Keys::default();
    let ctx = Context {
        http,
        now: chrono::Utc::now(),
        keys: &keys,
        state: None,
    };
    match sluice_events::refresh(&config, &ctx).await {
        Ok(r) => {
            for i in r.items {
                println!(
                    "{} | {} | {}",
                    i.item_type,
                    i.title,
                    serde_json::json!({"price": i.data["price"], "currency": i.data["currency"], "available": i.data["available"], "source": i.data["source"], "lines": i.data["line_count"]})
                );
            }
        }
        Err(e) => println!("error: {e}"),
    }
}
