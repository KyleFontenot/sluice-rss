//! Weather from Open-Meteo (forecast and air quality; free for
//! non-commercial use, no key, CC BY 4.0: every card links to
//! open-meteo.com), US alerts from api.weather.gov, and Open-Meteo's
//! geocoder for the location picker.
//!
//! One card per local day (`weather:<date>`), refreshed every 30 minutes.
//! Severe alerts are separate entries (`nws:<event>`), one per alert event:
//! NWS updates of the same event (its VTEC code) update the entry in place.

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::html::{clock, esc, link, num, table};
use crate::http::{get_json, get_text, parse_json};
use crate::{CardError, CardItem, Context, Location, Refresh, Units, WeatherConfig};

pub const ATTRIBUTION: &str = "Weather data by Open-Meteo.com";
pub const ATTRIBUTION_URL: &str = "https://open-meteo.com/";
const REFRESH: i64 = 30;

// ---- geocoding -----------------------------------------------------------------

/// A place the geocoder knows.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Place {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub country: Option<String>,
    pub country_code: Option<String>,
    pub admin1: Option<String>,
    pub timezone: Option<String>,
    pub population: Option<u64>,
}

impl From<Place> for Location {
    fn from(p: Place) -> Self {
        Self {
            name: p.name,
            lat: p.lat,
            lon: p.lon,
            country: p.country,
            country_code: p.country_code,
            admin1: p.admin1,
            timezone: p.timezone,
        }
    }
}

#[derive(Deserialize)]
struct GeoAnswer {
    #[serde(default)]
    results: Vec<GeoResult>,
}

#[derive(Deserialize)]
struct GeoResult {
    name: String,
    latitude: f64,
    longitude: f64,
    country: Option<String>,
    country_code: Option<String>,
    admin1: Option<String>,
    timezone: Option<String>,
    population: Option<u64>,
}

pub fn parse_geocode(body: &str) -> Result<Vec<Place>, CardError> {
    let answer: GeoAnswer = parse_json(body, "geocoding-api.open-meteo.com")?;
    Ok(answer
        .results
        .into_iter()
        .map(|r| Place {
            name: r.name,
            lat: r.latitude,
            lon: r.longitude,
            country: r.country,
            country_code: r.country_code,
            admin1: r.admin1,
            timezone: r.timezone,
            population: r.population,
        })
        .collect())
}

/// Places matching `query` (only the query is sent).
pub async fn geocode(http: &reqwest::Client, query: &str) -> Result<Vec<Place>, CardError> {
    let q = query.trim();
    if q.len() < 2 || q.len() > 100 {
        return Err(CardError::invalid(
            "type at least two letters of a place name",
        ));
    }
    // "New Orleans, LA": the geocoder matches names only, so search the
    // name and keep the places whose region or country fits the rest.
    let (name, qualifier) = match q.split_once(',') {
        Some((n, rest)) => (n.trim(), Some(rest.trim().to_lowercase())),
        None => (q, None),
    };
    let mut url = url::Url::parse("https://geocoding-api.open-meteo.com/v1/search")
        .map_err(|e| CardError::source(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("name", name)
        .append_pair("count", "10")
        .append_pair("language", "en")
        .append_pair("format", "json");
    let body = get_text(http, url.as_str(), "application/json").await?;
    let mut places = parse_geocode(&body)?;
    if let Some(q) = qualifier.filter(|q| !q.is_empty()) {
        let fits = |p: &Place| {
            let region = p.admin1.as_deref().unwrap_or("").to_lowercase();
            let country = p.country.as_deref().unwrap_or("").to_lowercase();
            let code = p.country_code.as_deref().unwrap_or("").to_lowercase();
            region.starts_with(&q)
                || country.starts_with(&q)
                || code == q
                || us_state(&q).is_some_and(|s| region == s)
        };
        if places.iter().any(fits) {
            places.retain(fits);
        }
    }
    Ok(places)
}

/// A US state's name from its postal code ("la" → "louisiana").
fn us_state(code: &str) -> Option<&'static str> {
    const STATES: [(&str, &str); 51] = [
        ("al", "alabama"),
        ("ak", "alaska"),
        ("az", "arizona"),
        ("ar", "arkansas"),
        ("ca", "california"),
        ("co", "colorado"),
        ("ct", "connecticut"),
        ("de", "delaware"),
        ("dc", "district of columbia"),
        ("fl", "florida"),
        ("ga", "georgia"),
        ("hi", "hawaii"),
        ("id", "idaho"),
        ("il", "illinois"),
        ("in", "indiana"),
        ("ia", "iowa"),
        ("ks", "kansas"),
        ("ky", "kentucky"),
        ("la", "louisiana"),
        ("me", "maine"),
        ("md", "maryland"),
        ("ma", "massachusetts"),
        ("mi", "michigan"),
        ("mn", "minnesota"),
        ("ms", "mississippi"),
        ("mo", "missouri"),
        ("mt", "montana"),
        ("ne", "nebraska"),
        ("nv", "nevada"),
        ("nh", "new hampshire"),
        ("nj", "new jersey"),
        ("nm", "new mexico"),
        ("ny", "new york"),
        ("nc", "north carolina"),
        ("nd", "north dakota"),
        ("oh", "ohio"),
        ("ok", "oklahoma"),
        ("or", "oregon"),
        ("pa", "pennsylvania"),
        ("ri", "rhode island"),
        ("sc", "south carolina"),
        ("sd", "south dakota"),
        ("tn", "tennessee"),
        ("tx", "texas"),
        ("ut", "utah"),
        ("vt", "vermont"),
        ("va", "virginia"),
        ("wa", "washington"),
        ("wv", "west virginia"),
        ("wi", "wisconsin"),
        ("wy", "wyoming"),
    ];
    STATES.iter().find(|(c, _)| *c == code).map(|(_, n)| *n)
}

// ---- conditions ------------------------------------------------------------------

/// A WMO weather code as words and an icon name. Icons: `clear`,
/// `partly`, `cloudy`, `fog`, `drizzle`, `rain`, `freezing`, `snow`,
/// `showers`, `thunder` (apps draw their own).
pub fn condition(code: i64) -> (&'static str, &'static str) {
    match code {
        0 => ("Clear", "clear"),
        1 => ("Mostly clear", "partly"),
        2 => ("Partly cloudy", "partly"),
        3 => ("Overcast", "cloudy"),
        45 | 48 => ("Fog", "fog"),
        51 | 53 | 55 => ("Drizzle", "drizzle"),
        56 | 57 => ("Freezing drizzle", "freezing"),
        61 => ("Light rain", "rain"),
        63 => ("Rain", "rain"),
        65 => ("Heavy rain", "rain"),
        66 | 67 => ("Freezing rain", "freezing"),
        71 => ("Light snow", "snow"),
        73 => ("Snow", "snow"),
        75 => ("Heavy snow", "snow"),
        77 => ("Snow grains", "snow"),
        80 | 81 => ("Showers", "showers"),
        82 => ("Heavy showers", "showers"),
        85 | 86 => ("Snow showers", "snow"),
        95 => ("Thunderstorms", "thunder"),
        96 | 99 => ("Thunderstorms with hail", "thunder"),
        _ => ("Unknown", "cloudy"),
    }
}

/// Air quality in words: US AQI for US places, the European index elsewhere.
pub fn aqi_category(value: f64, us: bool) -> &'static str {
    if us {
        match value {
            v if v <= 50.0 => "Good",
            v if v <= 100.0 => "Moderate",
            v if v <= 150.0 => "Unhealthy for sensitive groups",
            v if v <= 200.0 => "Unhealthy",
            v if v <= 300.0 => "Very unhealthy",
            _ => "Hazardous",
        }
    } else {
        match value {
            v if v <= 20.0 => "Good",
            v if v <= 40.0 => "Fair",
            v if v <= 60.0 => "Moderate",
            v if v <= 80.0 => "Poor",
            v if v <= 100.0 => "Very poor",
            _ => "Extremely poor",
        }
    }
}

pub fn uv_category(uv: f64) -> &'static str {
    match uv {
        v if v < 3.0 => "Low",
        v if v < 6.0 => "Moderate",
        v if v < 8.0 => "High",
        v if v < 11.0 => "Very high",
        _ => "Extreme",
    }
}

fn compass(deg: f64) -> &'static str {
    const POINTS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    POINTS[((deg.rem_euclid(360.0) + 22.5) / 45.0) as usize % 8]
}

// ---- forecast --------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct Forecast {
    pub utc_offset_seconds: i64,
    pub timezone: Option<String>,
    pub current: Current,
    pub hourly: Hourly,
    pub daily: Daily,
}

#[derive(Debug, Deserialize)]
pub struct Current {
    pub time: String,
    pub temperature_2m: Option<f64>,
    pub apparent_temperature: Option<f64>,
    pub relative_humidity_2m: Option<f64>,
    pub weather_code: Option<i64>,
    pub wind_speed_10m: Option<f64>,
    pub wind_direction_10m: Option<f64>,
    pub is_day: Option<i64>,
    pub precipitation: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct Hourly {
    pub time: Vec<String>,
    pub temperature_2m: Vec<Option<f64>>,
    pub precipitation_probability: Vec<Option<f64>>,
    pub weather_code: Vec<Option<i64>>,
}

#[derive(Debug, Deserialize)]
pub struct Daily {
    pub time: Vec<String>,
    pub weather_code: Vec<Option<i64>>,
    pub temperature_2m_max: Vec<Option<f64>>,
    pub temperature_2m_min: Vec<Option<f64>>,
    pub precipitation_sum: Vec<Option<f64>>,
    pub precipitation_probability_max: Vec<Option<f64>>,
    pub wind_speed_10m_max: Vec<Option<f64>>,
    pub sunrise: Vec<Option<String>>,
    pub sunset: Vec<Option<String>>,
    pub uv_index_max: Vec<Option<f64>>,
}

#[derive(Debug, Deserialize)]
pub struct AirQuality {
    pub current: AirNow,
}

#[derive(Debug, Deserialize)]
pub struct AirNow {
    pub us_aqi: Option<f64>,
    pub european_aqi: Option<f64>,
    pub pm2_5: Option<f64>,
    pub uv_index: Option<f64>,
}

pub fn forecast_url(c: &WeatherConfig) -> String {
    let (t, w, p) = match c.units {
        Units::Imperial => ("fahrenheit", "mph", "inch"),
        Units::Metric => ("celsius", "kmh", "mm"),
    };
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,wind_direction_10m,is_day,precipitation\
         &hourly=temperature_2m,precipitation_probability,weather_code\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum,precipitation_probability_max,wind_speed_10m_max,sunrise,sunset,uv_index_max\
         &timezone=auto&forecast_days=7&temperature_unit={t}&wind_speed_unit={w}&precipitation_unit={p}",
        c.location.lat, c.location.lon
    )
}

fn air_url(c: &WeatherConfig) -> String {
    format!(
        "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={}&longitude={}\
         &current=us_aqi,european_aqi,pm2_5,uv_index&timezone=auto",
        c.location.lat, c.location.lon
    )
}

fn local_naive(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").ok()
}

fn at<T: Copy>(v: &[Option<T>], i: usize) -> Option<T> {
    v.get(i).copied().flatten()
}

/// The card's data from a forecast (and air quality, when it came).
pub fn card_data(
    c: &WeatherConfig,
    f: &Forecast,
    air: Option<&AirQuality>,
) -> Result<(NaiveDate, serde_json::Value), CardError> {
    let now = local_naive(&f.current.time)
        .ok_or_else(|| CardError::source("open-meteo.com sent no current time"))?;
    let today = now.date();
    let imperial = c.units == Units::Imperial;
    let code = f.current.weather_code.unwrap_or(-1);
    let is_day = f.current.is_day != Some(0);
    let (text, icon) = condition(code);
    let current = json!({
        "time": f.current.time,
        "temp": f.current.temperature_2m,
        "feels_like": f.current.apparent_temperature,
        "humidity": f.current.relative_humidity_2m,
        "code": code,
        "condition": text,
        "icon": icon,
        "is_day": is_day,
        "wind_speed": f.current.wind_speed_10m,
        "wind_dir": f.current.wind_direction_10m.map(compass),
        "precip": f.current.precipitation,
    });
    // The next 24 hours from the current hour.
    let hour_start = now.format("%Y-%m-%dT%H:00").to_string();
    let first = f
        .hourly
        .time
        .iter()
        .position(|t| *t >= hour_start)
        .unwrap_or(0);
    let hourly: Vec<_> = (first..(first + 24).min(f.hourly.time.len()))
        .map(|i| {
            let code = at(&f.hourly.weather_code, i).unwrap_or(-1);
            json!({
                "time": f.hourly.time[i],
                "temp": at(&f.hourly.temperature_2m, i),
                "precip_prob": at(&f.hourly.precipitation_probability, i),
                "code": code,
                "icon": condition(code).1,
            })
        })
        .collect();
    let d = &f.daily;
    let daily: Vec<_> = (0..d.time.len())
        .map(|i| {
            let code = at(&d.weather_code, i).unwrap_or(-1);
            let (text, icon) = condition(code);
            json!({
                "date": d.time[i],
                "high": at(&d.temperature_2m_max, i),
                "low": at(&d.temperature_2m_min, i),
                "code": code,
                "condition": text,
                "icon": icon,
                "precip_sum": at(&d.precipitation_sum, i),
                "precip_prob": at(&d.precipitation_probability_max, i),
                "wind_max": at(&d.wind_speed_10m_max, i),
                "sunrise": d.sunrise.get(i).cloned().flatten(),
                "sunset": d.sunset.get(i).cloned().flatten(),
                "uv_max": at(&d.uv_index_max, i),
            })
        })
        .collect();
    let today_str = today.to_string();
    let today_row = daily
        .iter()
        .find(|r| r["date"] == today_str.as_str())
        .cloned()
        .unwrap_or_else(|| daily.first().cloned().unwrap_or_default());
    let us = c.location.is_us();
    let air = air.map(|a| {
        let index = if us {
            a.current.us_aqi
        } else {
            a.current.european_aqi
        };
        json!({
            "aqi": index,
            "scale": if us { "us" } else { "european" },
            "category": index.map(|v| aqi_category(v, us)),
            "pm2_5": a.current.pm2_5,
            "uv_index": a.current.uv_index,
            "uv_category": a.current.uv_index.map(uv_category),
        })
    });
    let data = json!({
        "location": {
            "name": c.location.name,
            "label": c.location.label(),
            "lat": c.location.lat,
            "lon": c.location.lon,
            "country": c.location.country,
            "timezone": f.timezone,
        },
        "units": if imperial { "imperial" } else { "metric" },
        "temp_unit": if imperial { "°F" } else { "°C" },
        "wind_unit": if imperial { "mph" } else { "km/h" },
        "precip_unit": if imperial { "in" } else { "mm" },
        "utc_offset_seconds": f.utc_offset_seconds,
        "current": current,
        "today": today_row,
        "hourly": hourly,
        "daily": daily,
        "air": air,
        "alerts": [],
        "attribution": {"text": ATTRIBUTION, "url": ATTRIBUTION_URL},
    });
    Ok((today, data))
}

fn deg(v: &serde_json::Value) -> String {
    v.as_f64()
        .map_or_else(|| "–".to_owned(), |t| format!("{}°", t.round()))
}

/// The HTML fallback of a weather card.
pub fn card_html(data: &serde_json::Value, updated: &str) -> String {
    let cur = &data["current"];
    let today = &data["today"];
    let unit = data["temp_unit"].as_str().unwrap_or("");
    let mut out = format!(
        "<p><strong>{}{} {}</strong>, feels like {}{}. High {}, low {}.",
        deg(&cur["temp"]),
        esc(unit.trim_start_matches('°')),
        esc(cur["condition"].as_str().unwrap_or("")),
        deg(&cur["feels_like"]),
        esc(unit.trim_start_matches('°')),
        deg(&today["high"]),
        deg(&today["low"]),
    );
    if let Some(p) = today["precip_prob"].as_f64() {
        out.push_str(&format!(" Chance of precipitation {p}%."));
    }
    if let Some(w) = cur["wind_speed"].as_f64() {
        out.push_str(&format!(
            " Wind {} {} {}.",
            esc(cur["wind_dir"].as_str().unwrap_or("")),
            num(w, 0),
            esc(data["wind_unit"].as_str().unwrap_or(""))
        ));
    }
    out.push_str("</p>");
    if let (Some(r), Some(s)) = (today["sunrise"].as_str(), today["sunset"].as_str()) {
        out.push_str(&format!("<p>Sunrise {}, sunset {}.", clock(r), clock(s)));
        if let Some(uv) = today["uv_max"].as_f64() {
            out.push_str(&format!(
                " UV index up to {} ({}).",
                num(uv, 0),
                uv_category(uv)
            ));
        }
        if let Some(aqi) = data["air"]["aqi"].as_f64() {
            out.push_str(&format!(
                " Air quality {} ({}).",
                num(aqi, 0),
                esc(data["air"]["category"].as_str().unwrap_or(""))
            ));
        }
        out.push_str("</p>");
    }
    let rows: Vec<Vec<String>> = data["daily"]
        .as_array()
        .map(|days| {
            days.iter()
                .map(|d| {
                    let date = d["date"].as_str().unwrap_or("");
                    let name = NaiveDate::parse_from_str(date, "%Y-%m-%d")
                        .map(|d| d.format("%a %-d").to_string())
                        .unwrap_or_default();
                    vec![
                        esc(&name),
                        esc(d["condition"].as_str().unwrap_or("")),
                        format!("{} / {}", deg(&d["high"]), deg(&d["low"])),
                        d["precip_prob"]
                            .as_f64()
                            .map_or_else(String::new, |p| format!("{p}%")),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    out.push_str(&table(
        &["Day", "Conditions", "High / low", "Precip."],
        &rows,
    ));
    out.push_str(&format!(
        "<p><small>Updated {}. {}.</small></p>",
        esc(updated),
        link(ATTRIBUTION_URL, ATTRIBUTION)
    ));
    out
}

// ---- alerts ----------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct Alerts {
    #[serde(default)]
    pub features: Vec<AlertFeature>,
}

#[derive(Debug, Deserialize)]
pub struct AlertFeature {
    pub properties: AlertProps,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertProps {
    pub id: String,
    #[serde(default)]
    pub area_desc: String,
    pub sent: Option<String>,
    pub onset: Option<String>,
    pub expires: Option<String>,
    pub ends: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message_type: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub urgency: String,
    #[serde(default)]
    pub certainty: String,
    #[serde(default)]
    pub event: String,
    pub sender_name: Option<String>,
    pub headline: Option<String>,
    pub description: Option<String>,
    pub instruction: Option<String>,
    #[serde(default)]
    pub parameters: serde_json::Value,
}

impl AlertProps {
    /// Alerts worth their own entry: severe or extreme ones, and warnings.
    pub fn is_severe(&self) -> bool {
        self.status == "Actual"
            && self.message_type != "Cancel"
            && (matches!(self.severity.as_str(), "Severe" | "Extreme")
                || self.event.ends_with("Warning"))
    }

    /// The alert's event, the same across its updates: the VTEC code's
    /// office, phenomenon, significance and number (`KEAX.SV.W.0547`), else
    /// the alert's own id.
    pub fn key(&self) -> String {
        let vtec = self.parameters["VTEC"]
            .as_array()
            .and_then(|v| v.first())
            .and_then(|v| v.as_str())
            .unwrap_or("");
        // /O.CON.KEAX.SV.W.0547.000000T0000Z-261223T0100Z/
        let parts: Vec<&str> = vtec.trim_matches('/').split('.').collect();
        if parts.len() >= 6 && parts[0].len() == 1 {
            format!("{}.{}.{}.{}", parts[2], parts[3], parts[4], parts[5])
        } else {
            self.id.rsplit(':').next().unwrap_or(&self.id).to_owned()
        }
    }
}

fn parse_time(s: Option<&str>) -> Option<DateTime<Utc>> {
    s.and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

pub fn parse_alerts(body: &str) -> Result<Vec<AlertProps>, CardError> {
    let alerts: Alerts = parse_json(body, "api.weather.gov")?;
    Ok(alerts.features.into_iter().map(|f| f.properties).collect())
}

/// An alert as an entry (unread when new; prominent in apps).
pub fn alert_item(a: &AlertProps, location: &Location, now: DateTime<Utc>) -> CardItem {
    let ends = parse_time(a.ends.as_deref())
        .or_else(|| parse_time(a.expires.as_deref()))
        .unwrap_or(now + Duration::hours(6));
    let sent = parse_time(a.sent.as_deref()).unwrap_or(now).min(now);
    let key = a.key();
    let paragraphs = |text: &str| {
        text.split("\n\n")
            .map(|p| format!("<p>{}</p>", esc(&p.replace('\n', " "))))
            .collect::<String>()
    };
    let mut html = String::new();
    if let Some(h) = &a.headline {
        html.push_str(&format!("<p><strong>{}</strong></p>", esc(h)));
    }
    html.push_str(&paragraphs(a.description.as_deref().unwrap_or("")));
    if let Some(i) = a.instruction.as_deref().filter(|i| !i.trim().is_empty()) {
        html.push_str(&format!("<h3>What to do</h3>{}", paragraphs(i)));
    }
    html.push_str(&format!(
        "<p><small>Areas: {}. Source: {}.</small></p>",
        esc(&a.area_desc),
        esc(a
            .sender_name
            .as_deref()
            .unwrap_or("National Weather Service"))
    ));
    let url = format!(
        "https://forecast.weather.gov/MapClick.php?lat={}&lon={}",
        location.lat, location.lon
    );
    CardItem {
        guid: format!("nws:{key}"),
        card_type: "weather_alert".into(),
        period: key,
        title: format!("{}: {}", a.event, location.name),
        html,
        url,
        data: json!({
            "event": a.event,
            "severity": a.severity,
            "urgency": a.urgency,
            "certainty": a.certainty,
            "headline": a.headline,
            "description": a.description,
            "instruction": a.instruction,
            "area": a.area_desc,
            "sender": a.sender_name,
            "onset": a.onset,
            "ends": ends.to_rfc3339(),
            "location": {"name": location.name, "label": location.label()},
            "source": {"text": "National Weather Service", "url": "https://www.weather.gov/"},
        }),
        expires_at: ends,
        published: sent,
        notable: true,
    }
}

async fn alerts(http: &reqwest::Client, l: &Location) -> Result<Vec<AlertProps>, CardError> {
    // NWS takes at most four decimals.
    let url = format!(
        "https://api.weather.gov/alerts/active?point={:.4},{:.4}",
        l.lat, l.lon
    );
    let body = get_text(http, &url, "application/geo+json").await?;
    parse_alerts(&body)
}

// ---- refresh ---------------------------------------------------------------------

pub async fn refresh(c: &WeatherConfig, ctx: &Context<'_>) -> Result<Refresh, CardError> {
    let forecast: Forecast = get_json(ctx.http, &forecast_url(c)).await?;
    // Air quality is a nicety: the card goes out without it.
    let air: Option<AirQuality> = match get_json(ctx.http, &air_url(c)).await {
        Ok(a) => Some(a),
        Err(e) => {
            tracing::debug!(error = %e, "air quality unavailable");
            None
        }
    };
    let (today, mut data) = card_data(c, &forecast, air.as_ref())?;
    let mut items = Vec::new();
    let mut complete = vec!["weather".to_owned()];
    if c.alerts && c.location.is_us() {
        match alerts(ctx.http, &c.location).await {
            Ok(list) => {
                let severe: Vec<&AlertProps> = list.iter().filter(|a| a.is_severe()).collect();
                let mut seen = std::collections::HashSet::new();
                for a in severe {
                    let item = alert_item(a, &c.location, ctx.now);
                    if item.expires_at > ctx.now && seen.insert(item.guid.clone()) {
                        items.push(item);
                    }
                }
                data["alerts"] = serde_json::Value::Array(
                    items
                        .iter()
                        .map(|i| {
                            json!({
                                "id": i.period,
                                "event": i.data["event"],
                                "severity": i.data["severity"],
                                "headline": i.data["headline"],
                                "ends": i.data["ends"],
                            })
                        })
                        .collect(),
                );
                complete.push("weather_alert".to_owned());
            }
            // Alerts already stored stay until they end.
            Err(e) => tracing::warn!(error = %e, "weather alerts unavailable"),
        }
    }
    let offset = Duration::seconds(forecast.utc_offset_seconds);
    let start = today.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc() - offset;
    let end = start + Duration::days(1);
    let updated = local_naive(&forecast.current.time)
        .map(|t| t.format("%-I:%M %p").to_string())
        .unwrap_or_default();
    let today_d = &data["today"];
    let title = format!(
        "{} weather: {}, {} / {}",
        c.location.name,
        today_d["condition"].as_str().unwrap_or("Forecast"),
        deg(&today_d["high"]),
        deg(&today_d["low"]),
    );
    let html = card_html(&data, &updated);
    items.insert(
        0,
        CardItem {
            guid: format!("weather:{today}"),
            card_type: "weather".into(),
            period: today.to_string(),
            title,
            html,
            url: format!(
                "https://open-meteo.com/en/forecast?latitude={}&longitude={}",
                c.location.lat, c.location.lon
            ),
            data,
            expires_at: end,
            published: start,
            notable: false,
        },
    );
    // Every 30 minutes, and just after local midnight for the new day.
    let next = (ctx.now + Duration::minutes(REFRESH)).min(end + Duration::minutes(2));
    Ok(Refresh {
        items,
        complete_types: complete,
        next_check: next,
    })
}
