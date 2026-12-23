//! Card configs (stored as a channel's `channel_type` + `config`) and the
//! items a refresh produces.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::CardError;

/// A place: what the geocoder returned, as the user picked it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    /// Country name, as the geocoder gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// ISO 3166-1 alpha-2 (`US`): US locations get NWS alerts and tides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    /// State or region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin1: Option<String>,
    /// IANA time zone (`America/Chicago`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

impl Location {
    pub fn is_us(&self) -> bool {
        self.country_code.as_deref() == Some("US")
            || self.country.as_deref() == Some("United States")
    }

    /// "New Orleans, Louisiana".
    pub fn label(&self) -> String {
        match &self.admin1 {
            Some(a) if !a.is_empty() && a != &self.name => format!("{}, {a}", self.name),
            _ => self.name.clone(),
        }
    }

    fn validate(&mut self) -> Result<(), CardError> {
        self.name = self.name.trim().to_owned();
        if self.name.is_empty() || self.name.len() > 120 {
            return Err(CardError::invalid("location.name is required"));
        }
        if !(self.lat.is_finite() && (-90.0..=90.0).contains(&self.lat))
            || !(self.lon.is_finite() && (-180.0..=180.0).contains(&self.lon))
        {
            return Err(CardError::invalid("location.lat/lon are out of range"));
        }
        // Four decimals (~10 m) is all any source uses; less to send.
        self.lat = (self.lat * 10_000.0).round() / 10_000.0;
        self.lon = (self.lon * 10_000.0).round() / 10_000.0;
        if let Some(tz) = &self.timezone
            && tz.parse::<chrono_tz::Tz>().is_err()
        {
            self.timezone = None;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Units {
    /// °F, mph, inches.
    #[default]
    Imperial,
    /// °C, km/h, millimetres.
    Metric,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeatherConfig {
    pub location: Location,
    #[serde(default)]
    pub units: Units,
    /// US severe weather alerts (api.weather.gov) as separate entries.
    #[serde(default = "yes")]
    pub alerts: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Stock,
    Index,
    Crypto,
    Fx,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Symbol {
    /// `AAPL`, `^SPX`, `BTC`, `EURUSD`.
    pub symbol: String,
    pub kind: SymbolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Filled in by `prepare`: the CoinGecko coin id for crypto (`bitcoin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarketsConfig {
    pub symbols: Vec<Symbol>,
    /// At the close, the day's card is marked unread again ("Markets at the close").
    #[serde(default)]
    pub close_post: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TideStation {
    pub id: String,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub distance_km: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkyConfig {
    pub location: Location,
    /// Tide predictions from the nearest NOAA station (US coasts).
    #[serde(default = "yes")]
    pub tides: bool,
    /// Filled in by `prepare` when a station is near enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tide_station: Option<TideStation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalendarConfig {
    /// Days shown, starting today (1: today only).
    #[serde(default = "one")]
    pub days_ahead: u8,
    /// Whose "today": an IANA zone (the app sends the device's). Defaults
    /// to the calendar's own `X-WR-TIMEZONE`, else UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Local hour from which the day's card is posted.
    #[serde(default = "five")]
    pub hour: u8,
    /// Set by the server: an ICS address is stored (it is never returned).
    #[serde(default)]
    pub ics_url_set: bool,
    /// The ICS address's host, for display (`calendar.google.com`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ics_host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Team {
    /// League name (`NFL`).
    pub league: String,
    /// TheSportsDB team id.
    pub team_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sport: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoresConfig {
    pub teams: Vec<Team>,
    /// Whose "today" (IANA zone); UTC when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

fn yes() -> bool {
    true
}
fn one() -> u8 {
    1
}
fn five() -> u8 {
    5
}

/// A card channel's configuration, tagged by type:
/// `{"type": "weather", "config": {...}}`. Stored as the channel's
/// `channel_type` and `config` ([`CardConfig::from_parts`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "config", rename_all = "snake_case")]
pub enum CardConfig {
    Weather(WeatherConfig),
    Markets(MarketsConfig),
    Sky(SkyConfig),
    Calendar(CalendarConfig),
    Scores(ScoresConfig),
}

fn valid_tz(tz: &mut Option<String>) {
    if tz
        .as_deref()
        .is_some_and(|t| t.parse::<chrono_tz::Tz>().is_err())
    {
        *tz = None;
    }
}

impl CardConfig {
    pub fn card_type(&self) -> &'static str {
        match self {
            Self::Weather(_) => "weather",
            Self::Markets(_) => "markets",
            Self::Sky(_) => "sky",
            Self::Calendar(_) => "calendar",
            Self::Scores(_) => "scores",
        }
    }

    pub fn from_parts(card_type: &str, config: serde_json::Value) -> Result<Self, CardError> {
        serde_json::from_value(serde_json::json!({ "type": card_type, "config": config }))
            .map_err(|e| CardError::invalid(e.to_string()))
    }

    pub fn config_json(&self) -> serde_json::Value {
        let mut whole = serde_json::to_value(self).unwrap_or_default();
        whole
            .get_mut("config")
            .map(serde_json::Value::take)
            .unwrap_or_default()
    }

    /// Checks and normalises what a client sent.
    pub fn validated(mut self) -> Result<Self, CardError> {
        match &mut self {
            Self::Weather(c) => c.location.validate()?,
            Self::Sky(c) => c.location.validate()?,
            Self::Markets(c) => {
                if c.symbols.is_empty() || c.symbols.len() > 20 {
                    return Err(CardError::invalid("give 1 to 20 symbols"));
                }
                let mut seen = std::collections::HashSet::new();
                for s in &mut c.symbols {
                    s.symbol = s.symbol.trim().to_uppercase();
                    let ok = !s.symbol.is_empty()
                        && s.symbol.len() <= 20
                        && s.symbol
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || "^.-=/".contains(ch));
                    if !ok {
                        return Err(CardError::invalid(format!(
                            "{:?} is not a symbol",
                            s.symbol
                        )));
                    }
                    if s.kind == SymbolKind::Fx {
                        s.symbol = s.symbol.replace('/', "");
                        if s.symbol.len() != 6 || !s.symbol.chars().all(|c| c.is_ascii_alphabetic())
                        {
                            return Err(CardError::invalid(
                                "an fx symbol is two currency codes, e.g. EURUSD",
                            ));
                        }
                    }
                    s.label = s
                        .label
                        .take()
                        .map(|l| l.trim().chars().take(60).collect::<String>())
                        .filter(|l| !l.is_empty());
                    if !seen.insert((s.symbol.clone(), s.kind)) {
                        return Err(CardError::invalid(format!("{} is listed twice", s.symbol)));
                    }
                }
            }
            Self::Calendar(c) => {
                c.days_ahead = c.days_ahead.clamp(1, 7);
                c.hour = c.hour.min(23);
                valid_tz(&mut c.timezone);
            }
            Self::Scores(c) => {
                if c.teams.is_empty() || c.teams.len() > 12 {
                    return Err(CardError::invalid("give 1 to 12 teams"));
                }
                for t in &c.teams {
                    if t.team_id.is_empty() || !t.team_id.chars().all(|c| c.is_ascii_digit()) {
                        return Err(CardError::invalid("team_id must be a TheSportsDB team id"));
                    }
                }
                valid_tz(&mut c.timezone);
            }
        }
        Ok(self)
    }

    /// The address that identifies the channel (unique per user), shown by
    /// compatibility clients as the feed address. `nonce` distinguishes
    /// channels that have nothing public to tell them apart (calendars).
    pub fn identity(&self, nonce: &str) -> String {
        let coords = |l: &Location| format!("{:.4},{:.4}", l.lat, l.lon);
        let rest = match self {
            Self::Weather(c) => coords(&c.location),
            Self::Sky(c) => coords(&c.location),
            Self::Markets(c) => {
                let mut s: Vec<String> = c.symbols.iter().map(|s| s.symbol.clone()).collect();
                s.sort();
                s.join(",")
            }
            Self::Calendar(_) => nonce.to_owned(),
            Self::Scores(c) => {
                let mut s: Vec<&str> = c.teams.iter().map(|t| t.team_id.as_str()).collect();
                s.sort_unstable();
                s.join(",")
            }
        };
        format!("sluice:card/{}/{rest}", self.card_type())
    }

    /// A title for a new channel.
    pub fn default_title(&self) -> String {
        match self {
            Self::Weather(c) => format!("Weather: {}", c.location.name),
            Self::Sky(c) => format!("Sky: {}", c.location.name),
            Self::Markets(c) => {
                let names: Vec<&str> = c
                    .symbols
                    .iter()
                    .take(4)
                    .map(|s| s.label.as_deref().unwrap_or(&s.symbol))
                    .collect();
                format!("Markets: {}", names.join(", "))
            }
            Self::Calendar(_) => "Your day".to_owned(),
            Self::Scores(c) => {
                let names: Vec<&str> = c.teams.iter().take(3).map(|t| t.name.as_str()).collect();
                format!("Scores: {}", names.join(", "))
            }
        }
    }

    /// The data provider's site (the channel's `site_url`).
    pub fn site_url(&self) -> &'static str {
        match self {
            Self::Weather(_) => "https://open-meteo.com/",
            Self::Markets(_) => "https://www.coingecko.com/",
            Self::Sky(_) => "https://tidesandcurrents.noaa.gov/",
            Self::Calendar(_) => "https://icalendar.org/",
            Self::Scores(_) => "https://www.thesportsdb.com/",
        }
    }
}

/// One card or notable item, ready to store as an entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CardItem {
    /// Stable within the channel: `weather:2026-12-22`, `nws:KEAX.SV.W.0547`.
    pub guid: String,
    /// `weather`, `weather_alert`, `markets`, `sky`, `calendar`, `scores`.
    pub card_type: String,
    /// What the card covers: a local date, an alert's id.
    pub period: String,
    pub title: String,
    /// Readable fallback for clients without card renderers (escaped here).
    pub html: String,
    /// Where the entry links to (the provider's page for the place).
    pub url: String,
    pub data: serde_json::Value,
    /// When the card stops being current (end of its day, an alert's end).
    pub expires_at: DateTime<Utc>,
    /// The entry's publication time (the period's start, an alert's sending).
    pub published: DateTime<Utc>,
    /// Worth the user's attention again even if already read (a new
    /// alert is unread anyway; the markets close with `close_post`).
    pub notable: bool,
}

/// What a refresh produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Refresh {
    pub items: Vec<CardItem>,
    /// Card types whose current items are exactly `items` (others of these
    /// types still current are over: a cancelled alert).
    pub complete_types: Vec<String>,
    /// When to refresh next.
    pub next_check: DateTime<Utc>,
}
