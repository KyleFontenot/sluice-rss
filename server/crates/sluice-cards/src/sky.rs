//! The almanac: sun (rise, set, twilight, golden hours, daylight and how
//! it changed since yesterday) and moon (phase, next full and new moons),
//! computed locally; tides from the nearest NOAA CO-OPS prediction station
//! (US coasts), found once when the channel is created.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::astro::{self, SunDay};
use crate::html::{esc, link, num, table};
use crate::http::{get_text, parse_json};
use crate::{CardError, CardItem, Context, Refresh, SkyConfig, TideStation};

/// A station farther than this isn't "your" tide.
const MAX_STATION_KM: f64 = 60.0;
const APPLICATION: &str = "sluice_feed_reader";

pub fn haversine_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (lat1, lon1) = (a.0.to_radians(), a.1.to_radians());
    let (lat2, lon2) = (b.0.to_radians(), b.1.to_radians());
    let h = ((lat2 - lat1) / 2.0).sin().powi(2)
        + lat1.cos() * lat2.cos() * ((lon2 - lon1) / 2.0).sin().powi(2);
    2.0 * 6371.0 * h.sqrt().asin()
}

#[derive(Debug, Deserialize)]
struct Stations {
    stations: Vec<StationRow>,
}

#[derive(Debug, Deserialize)]
struct StationRow {
    id: String,
    name: String,
    lat: f64,
    lng: f64,
    #[serde(default)]
    state: Option<String>,
}

/// The nearest station within [`MAX_STATION_KM`] from NOAA's station list.
pub fn nearest_station(body: &str, lat: f64, lon: f64) -> Result<Option<TideStation>, CardError> {
    let list: Stations = parse_json(body, "api.tidesandcurrents.noaa.gov")?;
    Ok(list
        .stations
        .into_iter()
        .map(|s| {
            let d = haversine_km((lat, lon), (s.lat, s.lng));
            (s, d)
        })
        .filter(|(_, d)| *d <= MAX_STATION_KM)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(s, d)| TideStation {
            id: s.id,
            name: match s.state.filter(|st| !st.is_empty()) {
                Some(st) => format!("{}, {st}", s.name),
                None => s.name,
            },
            lat: s.lat,
            lon: s.lng,
            distance_km: (d * 10.0).round() / 10.0,
        }))
}

/// Finds the tide station once, when the channel is created.
pub async fn prepare(mut c: SkyConfig, http: &reqwest::Client) -> Result<SkyConfig, CardError> {
    if !c.tides {
        c.tide_station = None;
        return Ok(c);
    }
    let near = c.tide_station.as_ref().is_some_and(|s| {
        haversine_km((c.location.lat, c.location.lon), (s.lat, s.lon)) <= MAX_STATION_KM
    });
    if !near {
        let body = get_text(
            http,
            "https://api.tidesandcurrents.noaa.gov/mdapi/prod/webapi/stations.json?type=tidepredictions",
            "application/json",
        )
        .await?;
        c.tide_station = nearest_station(&body, c.location.lat, c.location.lon)?;
    }
    Ok(c)
}

#[derive(Debug, Deserialize)]
struct Predictions {
    #[serde(default)]
    predictions: Vec<Prediction>,
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct Prediction {
    t: String,
    v: String,
    #[serde(rename = "type")]
    kind: String,
}

/// High and low tides: `[{time: "2026-12-22 04:27", type: high|low, height}]`
/// (station local time, feet above MLLW).
pub fn parse_predictions(body: &str) -> Result<Vec<Value>, CardError> {
    let p: Predictions = parse_json(body, "api.tidesandcurrents.noaa.gov")?;
    if let Some(e) = p.error {
        return Err(CardError::source(format!(
            "NOAA: {}",
            e["message"].as_str().unwrap_or("no predictions")
        )));
    }
    Ok(p.predictions
        .into_iter()
        .map(|p| {
            json!({
                "time": p.t.replace(' ', "T"),
                "type": if p.kind == "H" { "high" } else { "low" },
                "height": p.v.parse::<f64>().ok().map(|h| (h * 100.0).round() / 100.0),
            })
        })
        .collect())
}

async fn tides(
    http: &reqwest::Client,
    station: &TideStation,
    day: NaiveDate,
) -> Result<Vec<Value>, CardError> {
    let url = format!(
        "https://api.tidesandcurrents.noaa.gov/api/prod/datagetter?product=predictions&application={APPLICATION}\
         &begin_date={}&range=48&datum=MLLW&station={}&time_zone=lst_ldt&units=english&interval=hilo&format=json",
        day.format("%Y%m%d"),
        station.id
    );
    let body = get_text(http, &url, "application/json").await?;
    parse_predictions(&body)
}

fn local(t: Option<DateTime<Utc>>, tz: Tz) -> Value {
    t.map_or(Value::Null, |t| {
        json!(t.with_timezone(&tz).format("%Y-%m-%dT%H:%M").to_string())
    })
}

fn day_bounds(day: NaiveDate, tz: Tz) -> (DateTime<Utc>, DateTime<Utc>) {
    let start = |d: NaiveDate| {
        tz.from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap_or_default())
            .earliest()
            .map_or_else(
                || d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc(),
                |t| t.with_timezone(&Utc),
            )
    };
    (start(day), start(day.succ_opt().unwrap_or(day)))
}

/// The card's data for local day `day`.
pub fn card_data(c: &SkyConfig, tz: Tz, day: NaiveDate, now: DateTime<Utc>) -> Value {
    let (lat, lon) = (c.location.lat, c.location.lon);
    let (from, to) = day_bounds(day, tz);
    let sun: SunDay = astro::sun_day(from, to, lat, lon);
    let (yf, yt) = day_bounds(day.pred_opt().unwrap_or(day), tz);
    let yesterday = astro::sun_day(yf, yt, lat, lon);
    let moon = astro::moon(now.clamp(from, to));
    let pair = |p: Option<(DateTime<Utc>, DateTime<Utc>)>| {
        p.map_or(
            Value::Null,
            |(a, b)| json!({"start": local(Some(a), tz), "end": local(Some(b), tz)}),
        )
    };
    json!({
        "date": day.to_string(),
        "location": {
            "name": c.location.name, "label": c.location.label(),
            "lat": lat, "lon": lon, "timezone": tz.name(),
        },
        "sun": {
            "sunrise": local(sun.sunrise, tz),
            "sunset": local(sun.sunset, tz),
            "solar_noon": local(Some(sun.solar_noon), tz),
            "dawn": local(sun.dawn, tz),
            "dusk": local(sun.dusk, tz),
            "golden_morning": pair(sun.golden_morning),
            "golden_evening": pair(sun.golden_evening),
            "daylight_minutes": sun.daylight_seconds / 60,
            "daylight_change_seconds": sun.daylight_seconds - yesterday.daylight_seconds,
            "max_elevation": (sun.max_elevation * 10.0).round() / 10.0,
        },
        "moon": {
            "phase": (moon.phase * 1000.0).round() / 1000.0,
            "illumination": (moon.illumination * 1000.0).round() / 1000.0,
            "name": moon.name,
            "age_days": (moon.age_days * 10.0).round() / 10.0,
            "next_full": local(Some(moon.next_full), tz),
            "next_new": local(Some(moon.next_new), tz),
        },
        "tides": Value::Null,
    })
}

fn hm(minutes: i64) -> String {
    format!("{}h {:02}m", minutes / 60, minutes % 60)
}

fn clock_of(v: &Value) -> String {
    v.as_str()
        .map_or_else(|| "–".to_owned(), crate::html::clock)
}

pub fn card_html(data: &Value, updated: &str) -> String {
    let sun = &data["sun"];
    let change = sun["daylight_change_seconds"].as_i64().unwrap_or(0);
    let change_text = match change {
        0 => "the same as yesterday".to_owned(),
        c if c > 0 => format!("{}m {}s more than yesterday", c / 60, c % 60),
        c => format!("{}m {}s less than yesterday", -c / 60, -c % 60),
    };
    let mut out = format!(
        "<p><strong>Sunrise {}, sunset {}.</strong> {} of daylight, {}.</p>",
        clock_of(&sun["sunrise"]),
        clock_of(&sun["sunset"]),
        hm(sun["daylight_minutes"].as_i64().unwrap_or(0)),
        change_text
    );
    let mut rows = vec![
        vec!["Dawn".into(), clock_of(&sun["dawn"])],
        vec!["Solar noon".into(), clock_of(&sun["solar_noon"])],
        vec!["Dusk".into(), clock_of(&sun["dusk"])],
    ];
    if sun["golden_evening"].is_object() {
        rows.push(vec![
            "Evening golden hour".into(),
            format!(
                "{} to {}",
                clock_of(&sun["golden_evening"]["start"]),
                clock_of(&sun["golden_evening"]["end"])
            ),
        ]);
    }
    out.push_str(&table(&["Sun", "Time"], &rows));
    let moon = &data["moon"];
    out.push_str(&format!(
        "<p><strong>Moon:</strong> {}, {}% lit. Next full moon {}, next new moon {}.</p>",
        esc(moon["name"].as_str().unwrap_or("")),
        num(moon["illumination"].as_f64().unwrap_or(0.0) * 100.0, 0),
        esc(moon["next_full"]
            .as_str()
            .unwrap_or("")
            .get(..10)
            .unwrap_or("")),
        esc(moon["next_new"]
            .as_str()
            .unwrap_or("")
            .get(..10)
            .unwrap_or("")),
    ));
    if let Some(events) = data["tides"]["events"].as_array() {
        let rows: Vec<Vec<String>> = events
            .iter()
            .filter(|e| {
                e["time"]
                    .as_str()
                    .is_some_and(|t| t.starts_with(data["date"].as_str().unwrap_or("-")))
            })
            .map(|e| {
                vec![
                    esc(if e["type"] == "high" { "High" } else { "Low" }),
                    clock_of(&e["time"]),
                    e["height"]
                        .as_f64()
                        .map_or_else(String::new, |h| format!("{} ft", num(h, 1))),
                ]
            })
            .collect();
        out.push_str(&format!(
            "<p><strong>Tides</strong> at {} ({} km away):</p>",
            esc(data["tides"]["station"]["name"].as_str().unwrap_or("")),
            num(
                data["tides"]["station"]["distance_km"]
                    .as_f64()
                    .unwrap_or(0.0),
                0
            ),
        ));
        out.push_str(&table(&["Tide", "Time", "Height"], &rows));
    }
    out.push_str(&format!(
        "<p><small>Updated {}. Sun and moon computed by Sluice",
        esc(updated)
    ));
    if data["tides"].is_object() {
        out.push_str(&format!(
            "; tide predictions from {}",
            link(
                "https://tidesandcurrents.noaa.gov/",
                "NOAA Tides & Currents"
            )
        ));
    }
    out.push_str(".</small></p>");
    out
}

pub fn timezone_of(c: &SkyConfig) -> Tz {
    c.location
        .timezone
        .as_deref()
        .and_then(|t| t.parse().ok())
        .unwrap_or(Tz::UTC)
}

pub async fn refresh(c: &SkyConfig, ctx: &Context<'_>) -> Result<Refresh, CardError> {
    let tz = timezone_of(c);
    let day = ctx.now.with_timezone(&tz).date_naive();
    let mut data = card_data(c, tz, day, ctx.now);
    if let (true, Some(station)) = (c.tides, &c.tide_station) {
        match tides(ctx.http, station, day).await {
            Ok(events) => {
                data["tides"] = json!({
                    "station": station,
                    "datum": "MLLW",
                    "unit": "ft",
                    "events": events,
                    "source": {"text": "NOAA Tides & Currents", "url": "https://tidesandcurrents.noaa.gov/"},
                });
            }
            Err(e) => tracing::warn!(error = %e, "tide predictions unavailable"),
        }
    }
    let (start, end) = day_bounds(day, tz);
    let updated = ctx.now.with_timezone(&tz).format("%-I:%M %p").to_string();
    let sun = &data["sun"];
    let title = format!(
        "{}: sunrise {}, sunset {}, {}",
        c.location.name,
        clock_of(&sun["sunrise"]),
        clock_of(&sun["sunset"]),
        data["moon"]["name"].as_str().unwrap_or("").to_lowercase()
    );
    let html = card_html(&data, &updated);
    let url = match &c.tide_station {
        Some(s) if data["tides"].is_object() => {
            format!(
                "https://tidesandcurrents.noaa.gov/noaatidepredictions.html?id={}",
                s.id
            )
        }
        _ => "https://gml.noaa.gov/grad/solcalc/".to_owned(),
    };
    // Nothing changes within a day but the tides' availability: once a
    // day just after midnight, and again in six hours if tides failed.
    let tides_missing = c.tide_station.is_some() && c.tides && !data["tides"].is_object();
    let next = if tides_missing {
        (ctx.now + Duration::hours(1)).min(end + Duration::minutes(2))
    } else {
        end + Duration::minutes(2)
    };
    Ok(Refresh {
        items: vec![CardItem {
            guid: format!("sky:{day}"),
            card_type: "sky".into(),
            period: day.to_string(),
            title,
            html,
            url,
            data,
            expires_at: end,
            published: start,
            notable: false,
        }],
        complete_types: vec!["sky".into()],
        next_check: next,
    })
}
