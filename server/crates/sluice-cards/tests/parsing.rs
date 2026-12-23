//! Card sources parsed from captured responses (fixtures/, captured live
//! on 2026-12-22, except recurring.ics, written for the edge cases).

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use sluice_cards::*;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn new_orleans() -> Location {
    Location {
        name: "New Orleans".into(),
        lat: 29.9547,
        lon: -90.0751,
        country: Some("United States".into()),
        country_code: Some("US".into()),
        admin1: Some("Louisiana".into()),
        timezone: Some("America/Chicago".into()),
    }
}

#[test]
fn geocoder_results() {
    let places = weather::parse_geocode(&fixture("openmeteo_geocode.json")).unwrap();
    let p = &places[0];
    assert_eq!(p.name, "New Orleans");
    assert_eq!(p.country_code.as_deref(), Some("US"));
    assert_eq!(p.timezone.as_deref(), Some("America/Chicago"));
    assert!((p.lat - 29.95).abs() < 0.01);
}

#[test]
fn weather_card_from_forecast_and_air_quality() {
    let c = WeatherConfig {
        location: new_orleans(),
        units: Units::Imperial,
        alerts: true,
    };
    let f: weather::Forecast = serde_json::from_str(&fixture("openmeteo_forecast.json")).unwrap();
    let air: weather::AirQuality = serde_json::from_str(&fixture("openmeteo_air.json")).unwrap();
    let (day, data) = weather::card_data(&c, &f, Some(&air)).unwrap();
    assert_eq!(day, NaiveDate::from_ymd_opt(2026, 12, 22).unwrap());
    assert_eq!(data["temp_unit"], "°F");
    assert_eq!(data["current"]["condition"], "Partly cloudy");
    assert_eq!(data["current"]["icon"], "partly");
    assert_eq!(data["current"]["is_day"], false);
    assert_eq!(data["daily"].as_array().unwrap().len(), 7);
    let hourly = data["hourly"].as_array().unwrap();
    assert_eq!(hourly.len(), 24);
    // From the current hour on.
    assert_eq!(hourly[0]["time"], "2026-12-22T18:00");
    assert_eq!(data["air"]["scale"], "us");
    assert_eq!(data["air"]["category"], "Good");
    assert_eq!(
        data["attribution"]["text"],
        "Weather data by Open-Meteo.com"
    );
    let html = weather::card_html(&data, "6:30 PM");
    assert!(html.contains("open-meteo.com"), "{html}");
    assert!(html.contains("<table>"));
}

#[test]
fn wmo_codes() {
    assert_eq!(weather::condition(0), ("Clear", "clear"));
    assert_eq!(weather::condition(95).1, "thunder");
    assert_eq!(weather::condition(73).1, "snow");
    assert_eq!(
        weather::aqi_category(120.0, true),
        "Unhealthy for sensitive groups"
    );
    assert_eq!(weather::aqi_category(30.0, false), "Fair");
}

#[test]
fn nws_alerts_become_entries_keyed_by_event() {
    let alerts = weather::parse_alerts(&fixture("nws_alerts.json")).unwrap();
    assert!(!alerts.is_empty());
    let a = &alerts[0];
    assert!(a.is_severe());
    // Updates of one warning share its VTEC event code.
    assert_eq!(a.key(), "KEAX.SV.W.0547");
    let item = weather::alert_item(a, &new_orleans(), at("2026-12-23T00:40:00Z"));
    assert_eq!(item.guid, "nws:KEAX.SV.W.0547");
    assert_eq!(item.card_type, "weather_alert");
    assert!(item.notable);
    assert_eq!(item.expires_at, at("2026-12-23T01:00:00Z"));
    assert!(item.title.starts_with("Severe Thunderstorm Warning"));
    assert!(item.html.contains("What to do"));
}

#[test]
fn coingecko_markets_and_search() {
    let coins = markets::parse_coin_markets(&fixture("coingecko_markets.json")).unwrap();
    let btc = coins.iter().find(|c| c.id == "bitcoin").unwrap();
    assert!(btc.current_price.unwrap() > 0.0);
    assert!(btc.sparkline_in_7d.as_ref().unwrap().price.len() > 100);
    let hits = markets::parse_coin_search(&fixture("coingecko_search.json")).unwrap();
    assert_eq!(markets::pick_coin("BTC", &hits).unwrap().id, "bitcoin");
}

#[test]
fn frankfurter_series() {
    let s = markets::parse_fx_series(&fixture("frankfurter_series.json")).unwrap();
    assert!(s.rates.len() > 15);
    assert!(s.rates.values().all(|r| r.contains_key("USD")));
}

#[test]
fn finnhub_and_alphavantage_shapes() {
    // Shapes from the providers' documentation (keys can't be captured).
    let q = markets::parse_finnhub_quote(
        r#"{"c":261.74,"d":-1.52,"dp":-0.5774,"h":263.31,"l":260.68,"o":261.07,"pc":263.26,"t":1797973200}"#,
    )
    .unwrap();
    assert_eq!(q.c, Some(261.74));
    assert!(
        markets::parse_finnhub_quote(
            r#"{"c":0,"d":null,"dp":null,"h":0,"l":0,"o":0,"pc":0,"t":0}"#
        )
        .is_err()
    );
    let rows = markets::parse_alphavantage_daily(
        r#"{"Meta Data":{},"Time Series (Daily)":{
          "2026-12-21":{"1. open":"250.0","2. high":"255.0","3. low":"249.0","4. close":"254.0","5. volume":"1"},
          "2026-12-22":{"1. open":"254.0","2. high":"258.0","3. low":"253.0","4. close":"257.5","5. volume":"1"}}}"#,
    )
    .unwrap();
    assert_eq!(rows.last().unwrap().4, 257.5);
    assert!(matches!(
        markets::parse_alphavantage_daily(
            r#"{"Information":"Thank you for using Alpha Vantage! ... 25 requests per day"}"#
        ),
        Err(CardError::RateLimited(_))
    ));
    assert_eq!(markets::index_proxy("^SPX"), Some(("SPY", "S&P 500")));
}

#[test]
fn tide_station_and_predictions() {
    let s = sky::nearest_station(&fixture("noaa_stations.json"), 29.9547, -90.0751)
        .unwrap()
        .unwrap();
    assert_eq!(s.id, "8761927");
    assert!(s.distance_km < 15.0);
    // Honolulu has no station within reach in this list.
    assert!(
        sky::nearest_station(&fixture("noaa_stations.json"), 40.0, -100.0)
            .unwrap()
            .is_none()
    );
    let events = sky::parse_predictions(&fixture("noaa_tide_predictions.json")).unwrap();
    assert_eq!(events[0]["type"], "high");
    assert_eq!(events[0]["time"], "2026-12-22T04:27");
    assert!(
        sky::parse_predictions(r#"{"error":{"message":"No Predictions data was found."}}"#)
            .is_err()
    );
}

#[test]
fn sky_card() {
    let c = SkyConfig {
        location: new_orleans(),
        tides: false,
        tide_station: None,
    };
    let tz: Tz = "America/Chicago".parse().unwrap();
    let data = sky::card_data(
        &c,
        tz,
        NaiveDate::from_ymd_opt(2026, 12, 22).unwrap(),
        at("2026-12-22T18:00:00Z"),
    );
    // Published for New Orleans on 2026-12-22: sunrise 6:56 AM, sunset 5:06 PM.
    let rise = data["sun"]["sunrise"].as_str().unwrap();
    let set = data["sun"]["sunset"].as_str().unwrap();
    assert!(rise.starts_with("2026-12-22T06:5"), "{rise}");
    assert!(set.starts_with("2026-12-22T17:0"), "{set}");
    // Just after the solstice the days start getting longer.
    assert!(data["sun"]["daylight_change_seconds"].as_i64().unwrap() >= 0);
    assert!(data["moon"]["name"].is_string());
    let html = sky::card_html(&data, "noon");
    assert!(html.contains("Sunrise"));
}

#[test]
fn thesportsdb_teams_and_events() {
    let teams = scores::parse_teams(&fixture("thesportsdb_teams.json")).unwrap();
    let saints = teams
        .iter()
        .find(|t| t.name == "New Orleans Saints")
        .unwrap();
    assert_eq!(saints.league, "NFL");
    let last = scores::parse_events(&fixture("thesportsdb_last.json")).unwrap();
    let next = scores::parse_events(&fixture("thesportsdb_next.json")).unwrap();
    assert!(!last.is_empty() && !next.is_empty());
    let g = &last[0];
    assert_eq!(g.start(), Some(at("2026-12-20T18:00:00Z")));
    let tz: Tz = "America/Chicago".parse().unwrap();
    let json = g.json(g.id_home_team.as_deref().unwrap(), "Home", tz);
    assert_eq!(json["finished"], true);
    assert_eq!(json["result"], "W");
    assert_eq!(json["local_start"], "2026-12-20T12:00");
}

// ---- calendars -------------------------------------------------------------------

fn titles_on(cal: &calendar::Calendar, tz: Tz, day: (i32, u32, u32)) -> Vec<(String, String)> {
    let data = calendar::card_data(
        cal,
        tz,
        NaiveDate::from_ymd_opt(day.0, day.1, day.2).unwrap(),
        1,
    );
    data["days"][0]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["title"].as_str().unwrap().to_owned(),
                e["start"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn public_holidays_calendar() {
    let cal = calendar::parse(&fixture("us_holidays.ics")).unwrap();
    assert_eq!(cal.name.as_deref(), Some("Holidays in United States"));
    let tz: Tz = "America/Chicago".parse().unwrap();
    let xmas = titles_on(&cal, tz, (2026, 12, 25));
    assert!(
        xmas.iter()
            .any(|(t, d)| t == "Christmas Day" && d == "2026-12-25"),
        "{xmas:?}"
    );
    // All-day events are dates: Christmas isn't on the 24th in any zone.
    let eve = titles_on(&cal, "Pacific/Honolulu".parse().unwrap(), (2026, 12, 24));
    assert!(!eve.iter().any(|(t, _)| t == "Christmas Day"), "{eve:?}");
}

#[test]
fn recurrences_exceptions_and_time_zones() {
    let cal = calendar::parse(&fixture("recurring.ics")).unwrap();
    let ny: Tz = "America/New_York".parse().unwrap();
    // Monday Nov 2, 2026, the day after DST ended: the weekly 9:00 standup
    // stays at 9:00 local.
    let mon = titles_on(&cal, ny, (2026, 11, 2));
    let has =
        |list: &[(String, String)], t: &str, s: &str| list.iter().any(|(a, b)| a == t && b == s);
    assert!(has(&mon, "Standup", "2026-11-02T09:00"), "{mon:?}");
    // A UTC event shown in the reader's zone.
    assert!(has(&mon, "Quarterly review", "2026-11-02T14:00"), "{mon:?}");
    // Multi-day all-day event, on each of its days.
    assert!(has(&mon, "Conference", "2026-11-02"), "{mon:?}");
    // Windows zone names.
    assert!(has(&mon, "Outlook call", "2026-11-02T11:00"), "{mon:?}");
    // An event running past midnight shows on the next day too.
    assert!(mon.iter().any(|(t, _)| t == "Late show"), "{mon:?}");
    // Cancelled events are left out.
    assert!(!mon.iter().any(|(t, _)| t == "Cancelled thing"));
    // EXDATE: no standup on Wednesday Nov 4 (the conference continues).
    let wed = titles_on(&cal, ny, (2026, 11, 4));
    assert!(!wed.iter().any(|(t, _)| t == "Standup"), "{wed:?}");
    assert!(has(&wed, "Conference", "2026-11-02"), "{wed:?}");
    // RECURRENCE-ID: Friday's standup moved to 11:30.
    let fri = titles_on(&cal, ny, (2026, 11, 6));
    assert!(has(&fri, "Standup (moved)", "2026-11-06T11:30"), "{fri:?}");
    assert!(!fri.iter().any(|(t, _)| t == "Standup"), "{fri:?}");
    // Yearly all-day recurrence from 2000; monthly with an UNTIL date.
    assert!(
        titles_on(&cal, ny, (2026, 6, 15))
            .iter()
            .any(|(t, _)| t == "Birthday")
    );
    assert!(
        titles_on(&cal, ny, (2026, 12, 1))
            .iter()
            .any(|(t, _)| t == "Rent")
    );
    assert!(
        !titles_on(&cal, ny, (2027, 1, 1))
            .iter()
            .any(|(t, _)| t == "Rent")
    );
    // The same calendar read in Los Angeles: the standup is at 6:00.
    let la: Tz = "America/Los_Angeles".parse().unwrap();
    assert!(has(
        &titles_on(&cal, la, (2026, 11, 2)),
        "Standup",
        "2026-11-02T06:00"
    ));
}

#[test]
fn calendar_addresses() {
    assert_eq!(
        calendar::fetch_address("webcal://p01-caldav.icloud.com/published/2/abc").unwrap(),
        "https://p01-caldav.icloud.com/published/2/abc"
    );
    assert!(calendar::fetch_address("file:///etc/passwd").is_err());
    assert!(calendar::parse("<html>not a calendar</html>").is_err());
    assert_eq!(
        calendar::parse_tzid("/mozilla.org/20050126_1/America/New_York"),
        Some(chrono_tz::America::New_York)
    );
    assert_eq!(
        calendar::parse_duration("PT1H30M"),
        Some(chrono::Duration::minutes(90))
    );
    assert_eq!(
        calendar::parse_duration("P1W"),
        Some(chrono::Duration::weeks(1))
    );
}

// ---- configs ---------------------------------------------------------------------

#[test]
fn configs_validate_and_identify() {
    let c = CardConfig::from_parts(
        "markets",
        serde_json::json!({"symbols": [{"symbol": " aapl ", "kind": "stock"}, {"symbol": "eur/usd", "kind": "fx"}]}),
    )
    .unwrap()
    .validated()
    .unwrap();
    let CardConfig::Markets(m) = &c else { panic!() };
    assert_eq!(m.symbols[0].symbol, "AAPL");
    assert_eq!(m.symbols[1].symbol, "EURUSD");
    assert_eq!(c.identity(""), "sluice:card/markets/AAPL,EURUSD");
    assert!(
        CardConfig::from_parts("markets", serde_json::json!({"symbols": []}))
            .unwrap()
            .validated()
            .is_err()
    );
    let w = CardConfig::from_parts(
        "weather",
        serde_json::json!({"location": {"name": "New Orleans", "lat": 29.954651, "lon": -90.075073}}),
    )
    .unwrap()
    .validated()
    .unwrap();
    let CardConfig::Weather(wc) = &w else {
        panic!()
    };
    assert_eq!(wc.units, Units::Imperial);
    assert!(wc.alerts);
    assert_eq!(w.identity(""), "sluice:card/weather/29.9547,-90.0751");
    assert!(
        CardConfig::from_parts(
            "weather",
            serde_json::json!({"location": {"name": "x", "lat": 95, "lon": 0}})
        )
        .unwrap()
        .validated()
        .is_err()
    );
    // A calendar's config never holds its address.
    let cal = CardConfig::from_parts(
        "calendar",
        serde_json::json!({"ics_url": "https://secret.example/x.ics"}),
    )
    .unwrap();
    assert!(!cal.config_json().to_string().contains("secret"));
}
