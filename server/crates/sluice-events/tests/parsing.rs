//! Parsers against answers captured from the real services (trimmed;
//! see tests/fixtures).

use chrono::Utc;
use serde_json::Value;
use sluice_events::price::{self, PriceState};
use sluice_events::releases::{self, ReleaseState};
use sluice_events::{
    PriceConfig, QuakesConfig, ReleaseSource, ReleaseTrack, ReleasesConfig, quakes, webhook,
};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}
fn json(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap()
}

#[test]
fn amazon_product_page() {
    let o = price::from_html(
        &fixture("amazon_product.html"),
        "https://www.amazon.com/dp/B0D1XD1ZV3",
    )
    .unwrap();
    assert_eq!(o.price, Some(262.95));
    assert_eq!(o.currency.as_deref(), Some("USD"));
    assert_eq!(o.available, Some(true));
    assert_eq!(o.source, "amazon");
    assert!(o.title.unwrap().starts_with("Apple AirPods Pro 2"));
    assert!(!price::amazon_robot_check(
        200,
        &fixture("amazon_product.html")
    ));
}

#[test]
fn amazon_robot_check_page() {
    // What Amazon served Sluice's own client (Dec 2026): an interstitial
    // asking the visitor to click to continue shopping.
    let page = fixture("amazon_robot.html");
    assert!(price::amazon_robot_check(200, &page));
    assert!(sluice_events::page::blocked_by(200, &page).is_some());
    assert!(price::from_html(&page, "https://www.amazon.com/dp/B0D1XD1ZV3").is_none());
}

#[test]
fn json_ld_stores() {
    let o = price::from_html(
        &fixture("adafruit_product.html"),
        "https://www.adafruit.com/product/4296",
    )
    .unwrap();
    assert_eq!(
        (
            o.price,
            o.currency.as_deref(),
            o.available,
            o.source.as_str()
        ),
        (Some(120.0), Some("USD"), Some(true), "json-ld")
    );
    assert_eq!(
        o.title.as_deref(),
        Some("Raspberry Pi 4 Model B - 4 GB RAM")
    );
    let o = price::from_html(
        &fixture("sparkfun_product.html"),
        "https://www.sparkfun.com/sparkfun-redboard-qwiic.html",
    )
    .unwrap();
    assert_eq!((o.price, o.currency.as_deref()), (Some(21.95), Some("USD")));
}

#[test]
fn shopify_product_json() {
    let o = price::from_shopify(&json("shopify_product.json"), None).unwrap();
    assert_eq!(o.price, Some(128.0));
    assert_eq!(o.available, Some(true));
    assert_eq!(o.title.as_deref(), Some("The Jack in Smoke Oxford"));
    assert!(o.image.unwrap().starts_with("https://cdn.shopify.com/"));
}

#[test]
fn bot_walls_are_recognised() {
    assert_eq!(
        sluice_events::page::blocked_by(403, &fixture("cloudflare_challenge.html")),
        Some("a Cloudflare bot check")
    );
    assert_eq!(
        sluice_events::page::blocked_by(200, &fixture("walmart_robot.html")),
        Some("a robot check")
    );
    assert!(sluice_events::page::blocked_by(429, "local_rate_limited").is_some());
    assert!(
        price::from_html(
            &fixture("walmart_robot.html"),
            "https://www.walmart.com/ip/1"
        )
        .is_none()
    );
}

#[test]
fn price_history_survives_json() {
    let c = PriceConfig {
        url: "https://shop.example/products/x".into(),
        notify_any_drop: true,
        target_price: None,
        drop_percent: None,
        notify_back_in_stock: true,
        interval_minutes: 360,
    };
    let o = price::from_shopify(&json("shopify_product.json"), None).unwrap();
    let (_, s) = price::decide(&c, PriceState::default(), o.clone(), Utc::now());
    let s: PriceState = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    let cheaper = price::Offer {
        price: Some(99.0),
        ..o
    };
    let (items, _) = price::decide(&c, s, cheaper, Utc::now());
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].data["previous_price"], 128.0);
    assert!(items[1].title.contains("−23%"), "{}", items[1].title);
}

fn rc(source: ReleaseSource, name: &str) -> ReleasesConfig {
    ReleasesConfig {
        source,
        name: name.into(),
        track: ReleaseTrack::Releases,
        include_prereleases: false,
        tag_pattern: None,
        interval_minutes: 180,
    }
}

#[test]
fn github_releases() {
    let list = releases::parse_forge_releases(&json("github_releases_ripgrep.json"));
    assert_eq!(list[0].version, "16.0.0");
    assert!(list[0].notes.as_deref().unwrap().len() > 100);
    let c = rc(ReleaseSource::Github, "BurntSushi/ripgrep");
    // First check: the newest only.
    let (items, state) =
        releases::decide(&c, ReleaseState::default(), list.clone(), None, Utc::now());
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].guid, "release:16.0.0");
    assert!(
        items[0].html.contains("<blockquote>"),
        "notes rendered from markdown"
    );
    // Nothing new, nothing posted; a new version posts once.
    let (items, state) = releases::decide(&c, state, list.clone(), None, Utc::now());
    assert!(items.is_empty());
    let mut newer = list;
    newer.insert(
        0,
        releases::Release {
            version: "16.1.0".into(),
            name: None,
            notes: Some("* fix".into()),
            url: "https://github.com/BurntSushi/ripgrep/releases/tag/16.1.0".into(),
            published: None,
            prerelease: false,
        },
    );
    newer.insert(
        0,
        releases::Release {
            version: "17.0.0-rc.1".into(),
            name: None,
            notes: None,
            url: String::new(),
            published: None,
            prerelease: true,
        },
    );
    let (items, state) = releases::decide(&c, state, newer, None, Utc::now());
    assert_eq!(items.len(), 1, "the prerelease is left out");
    assert_eq!(items[0].data["previous_version"], "16.0.0");
    assert_eq!(state.latest.as_deref(), Some("16.1.0"));
}

#[test]
fn gitlab_and_codeberg_only_newer() {
    let list = releases::parse_gitlab_releases(&json("gitlab_releases.json"));
    assert_eq!(list.len(), 4);
    let c = rc(ReleaseSource::Gitlab, "gitlab-org/gitlab-runner");
    let (items, state) =
        releases::decide(&c, ReleaseState::default(), list.clone(), None, Utc::now());
    assert_eq!(
        items[0].data["version"], "v19.7.0",
        "the highest version, not the first listed"
    );
    // An older patch release published later doesn't post.
    let mut later = list;
    later.push(releases::Release {
        version: "v19.6.4".into(),
        name: None,
        notes: None,
        url: String::new(),
        published: None,
        prerelease: false,
    });
    let (items, _) = releases::decide(&c, state, later, None, Utc::now());
    assert!(items.is_empty());
    let list = releases::parse_forge_releases(&json("codeberg_releases.json"));
    assert_eq!(list[0].version, "v15.0.14");
}

#[test]
fn registries() {
    let crates = releases::parse_crates(&json("crates_serde.json"));
    assert_eq!(crates[0].version, "1.0.157");
    let (items, _) = releases::decide(
        &rc(ReleaseSource::Crates, "serde_json"),
        ReleaseState::default(),
        crates,
        Some("A JSON serialization file format"),
        Utc::now(),
    );
    assert_eq!(items[0].title, "serde_json 1.0.157");
    assert!(items[0].html.contains("JSON serialization"));

    let pypi = releases::parse_pypi(&json("pypi_requests.json"));
    let (items, _) = releases::decide(
        &rc(ReleaseSource::Pypi, "requests"),
        ReleaseState::default(),
        pypi,
        None,
        Utc::now(),
    );
    assert_eq!(items[0].data["version"], "2.34.2");

    let npm =
        releases::parse_npm_dist_tags(&json("npm_disttags_typescript.json"), "typescript", false);
    assert_eq!(npm.len(), 1);
    let all =
        releases::parse_npm_dist_tags(&json("npm_disttags_typescript.json"), "typescript", true);
    assert!(all.len() > 1);

    let docker = releases::parse_dockerhub(
        &json("dockerhub_nginx_tags.json"),
        "https://hub.docker.com/_/nginx/tags",
    );
    let c = rc(ReleaseSource::Dockerhub, "library/nginx");
    let kept: Vec<String> = releases::eligible(&c, docker.clone())
        .into_iter()
        .map(|r| r.version)
        .collect();
    assert!(kept.contains(&"1.30.9".to_owned()));
    assert!(
        !kept
            .iter()
            .any(|t| t.contains("perl") || t.contains("trixie") || t == "stable")
    );
    let (items, _) = releases::decide(&c, ReleaseState::default(), docker, None, Utc::now());
    assert_eq!(items[0].data["version"], "1.30.9");

    let ghcr = releases::parse_oci_tags(
        &json("ghcr_tags.json"),
        "https://ghcr.io/home-assistant/home-assistant",
    );
    let c = rc(ReleaseSource::Ghcr, "home-assistant/home-assistant");
    let kept = releases::eligible(&c, ghcr);
    assert!(
        kept.iter()
            .all(|r| !r.version.contains('b') && !r.version.contains("dev"))
    );
}

#[test]
fn usgs_feed() {
    let qs = quakes::parse_feed(&json("usgs_2.5_day.geojson"));
    assert!(qs.len() > 5);
    let q = &qs[0];
    assert!(q.url.starts_with("https://earthquake.usgs.gov/"));
    let c = QuakesConfig {
        min_magnitude: 2.5,
        significant_only: false,
        area: None,
        interval_minutes: 10,
    };
    let selected = quakes::select(&c, qs.clone());
    assert!(selected.windows(2).all(|w| w[0].0.time >= w[1].0.time));
    let state = quakes::QuakeState::default();
    assert_eq!(
        quakes::plan(&state, &selected).len(),
        5,
        "a first check posts the newest five"
    );
    let item = quakes::item(&c, &selected[0].0, None, None, false, false);
    assert_eq!(item.guid, format!("quake:{}", selected[0].0.id));
    assert!(item.html.contains("Depth"));
    // A revision upward matters; a small one doesn't.
    let before = quakes::Posted {
        updated: 1,
        mag: Some(5.0),
        alert: None,
        tsunami: false,
        time: 0,
        map: None,
    };
    let mut up = selected[0].0.clone();
    up.mag = Some(5.4);
    assert!(quakes::revision_matters(&before, &up));
    up.mag = Some(5.1);
    assert!(!quakes::revision_matters(&before, &up));
    up.alert = Some("yellow".into());
    assert!(quakes::revision_matters(&before, &up));
    let sig = quakes::parse_feed(&json("usgs_significant_month.geojson"));
    assert!(sig.iter().all(|q| q.sig.unwrap_or(0) >= 600));
}

#[test]
fn webhook_payloads() {
    use std::collections::HashMap;
    let h = |p: &[(&str, &str)]| {
        p.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<HashMap<_, _>>()
    };
    let ct = h(&[("content-type", "application/json")]);
    let m = webhook::parse(&ct, br#"{"topic":"backups","title":"Backup failed","message":"disk full","priority":5,"tags":["warning"],"click":"https://nas.example/logs"}"#).unwrap();
    assert_eq!(
        (m.format, m.priority, m.url.as_deref()),
        ("ntfy", Some(5), Some("https://nas.example/logs"))
    );
    let m = webhook::parse(&ct, br#"{"title":"Hi","message":"**bold**","priority":8,"extras":{"client::display":{"contentType":"text/markdown"}}}"#).unwrap();
    assert_eq!(m.format, "gotify");
    assert!(
        webhook::item(&m, "g".into(), Utc::now())
            .html
            .contains("<strong>bold</strong>")
    );
    let m = webhook::parse(&ct, br#"{"message":"The washer is done","title":"Laundry","data":{"url":"https://ha.example/lovelace"}}"#).unwrap();
    assert_eq!(
        (m.format, m.title.as_deref()),
        ("home_assistant", Some("Laundry"))
    );
    let m = webhook::parse(&ct, br#"{"heartbeat":{"status":0,"msg":"timeout"},"monitor":{"name":"Blog","url":"https://blog.example"},"msg":"[Blog] [Down] timeout"}"#).unwrap();
    assert_eq!(
        (m.format, m.title.as_deref(), m.alarm),
        ("uptime_kuma", Some("Blog is down"), true)
    );
    let m = webhook::parse(&ct, br#"{"version":"4","status":"firing","receiver":"sluice","externalURL":"https://am.example","commonLabels":{"alertname":"DiskFull"},"alerts":[{"status":"firing","labels":{"alertname":"DiskFull","instance":"nas:9100"},"annotations":{"summary":"Disk 95% full"}}]}"#).unwrap();
    assert_eq!(
        (m.format, m.title.as_deref()),
        ("alertmanager", Some("[FIRING] DiskFull"))
    );
    assert!(m.body.unwrap().contains("nas:9100"));
    let gh = h(&[
        ("content-type", "application/json"),
        ("x-github-event", "workflow_run"),
    ]);
    let m = webhook::parse(&gh, br#"{"action":"completed","workflow_run":{"name":"CI","conclusion":"failure","head_branch":"main","html_url":"https://github.com/o/r/actions/runs/1"},"repository":{"full_name":"o/r"},"sender":{"login":"octo"}}"#).unwrap();
    assert_eq!(m.title.as_deref(), Some("o/r: CI failure on main"));
    assert!(m.alarm);
    let gh = h(&[
        ("content-type", "application/json"),
        ("x-github-event", "release"),
    ]);
    let m = webhook::parse(&gh, br#"{"action":"published","release":{"tag_name":"v1.2.0","name":"v1.2.0","body":"- new","html_url":"https://github.com/o/r/releases/tag/v1.2.0"},"repository":{"full_name":"o/r"}}"#).unwrap();
    assert_eq!(m.title.as_deref(), Some("o/r v1.2.0 published"));
}
