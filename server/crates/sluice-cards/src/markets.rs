//! Markets: one card per trading day, refreshed while markets are open,
//! with a last update after the close.
//!
//! Sources (none of them needs the user's identity):
//!
//! - crypto: CoinGecko's keyless public API (`/coins/markets`, one call per
//!   refresh for every coin; 7-day sparkline). "Data provided by CoinGecko".
//! - fx: Frankfurter (ECB reference rates, daily; no key, no quota).
//! - stocks and indexes: there is no free, keyless source whose terms allow
//!   this (Stooq's CSV quotes are gone and its downloads sit behind a bot
//!   check; Yahoo's and Nasdaq's endpoints aren't public APIs). With the
//!   user's own free Finnhub key: quotes (`/quote`) every 15 minutes while
//!   open, and an intraday line built from those polls. With an Alpha
//!   Vantage key (25 requests a day): daily closes, fetched once per
//!   trading day and once after the close. Indexes are shown through the
//!   ETF that tracks them (S&P 500 through SPY), since neither free tier
//!   serves index values; the card says so.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::html::{esc, link, num, table};
use crate::http::{get_json, get_text, parse_json};
use crate::nyse::{self, Session};
use crate::{CardError, CardItem, Context, Keys, MarketsConfig, Refresh, Symbol, SymbolKind};

pub const DISCLAIMER: &str = "Delayed data. Not investment advice.";
const INTRADAY_POINTS: usize = 160;

/// ETFs standing in for indexes: (index symbols, ETF, index name).
const INDEX_PROXIES: [(&[&str], &str, &str); 6] = [
    (&["^SPX", "^GSPC", "SPX", "^SP500"], "SPY", "S&P 500"),
    (&["^DJI", "DJI", "^DJIA"], "DIA", "Dow Jones"),
    (&["^NDX", "NDX"], "QQQ", "Nasdaq-100"),
    (&["^IXIC", "IXIC", "^COMP"], "ONEQ", "Nasdaq Composite"),
    (&["^RUT", "RUT"], "IWM", "Russell 2000"),
    (&["^VIX", "VIX"], "VIXY", "VIX"),
];

/// The ETF and name an index is shown through.
pub fn index_proxy(symbol: &str) -> Option<(&'static str, &'static str)> {
    INDEX_PROXIES
        .iter()
        .find(|(names, _, _)| names.contains(&symbol))
        .map(|(_, etf, name)| (*etf, *name))
}

// ---- CoinGecko -------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CoinMarket {
    pub id: String,
    pub symbol: String,
    pub name: String,
    pub current_price: Option<f64>,
    pub high_24h: Option<f64>,
    pub low_24h: Option<f64>,
    pub price_change_24h: Option<f64>,
    pub price_change_percentage_24h: Option<f64>,
    pub last_updated: Option<String>,
    pub sparkline_in_7d: Option<Sparkline>,
}

#[derive(Debug, Deserialize)]
pub struct Sparkline {
    #[serde(default)]
    pub price: Vec<f64>,
}

pub fn parse_coin_markets(body: &str) -> Result<Vec<CoinMarket>, CardError> {
    parse_json(body, "api.coingecko.com")
}

#[derive(Debug, Deserialize)]
struct CoinSearch {
    #[serde(default)]
    coins: Vec<CoinHit>,
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct CoinHit {
    pub id: String,
    pub name: String,
    pub symbol: String,
    pub market_cap_rank: Option<u64>,
}

pub fn parse_coin_search(body: &str) -> Result<Vec<CoinHit>, CardError> {
    let s: CoinSearch = parse_json(body, "api.coingecko.com")?;
    Ok(s.coins)
}

/// Coins matching a symbol or name, best ranked first.
pub async fn search_coins(http: &reqwest::Client, query: &str) -> Result<Vec<CoinHit>, CardError> {
    let mut url = url::Url::parse("https://api.coingecko.com/api/v3/search")
        .map_err(|e| CardError::source(e.to_string()))?;
    url.query_pairs_mut().append_pair("query", query.trim());
    let body = get_text(http, url.as_str(), "application/json").await?;
    parse_coin_search(&body)
}

/// The CoinGecko id for a ticker (`BTC` → `bitcoin`): an exact symbol
/// match with the best market cap rank, else an exact id or name.
pub fn pick_coin<'a>(symbol: &str, hits: &'a [CoinHit]) -> Option<&'a CoinHit> {
    let s = symbol.to_lowercase();
    hits.iter()
        .filter(|h| h.symbol.to_lowercase() == s)
        .min_by_key(|h| h.market_cap_rank.unwrap_or(u64::MAX))
        .or_else(|| {
            hits.iter()
                .find(|h| h.id == s || h.name.to_lowercase() == s)
        })
}

async fn coin_markets(http: &reqwest::Client, ids: &[&str]) -> Result<Vec<CoinMarket>, CardError> {
    let url = format!(
        "https://api.coingecko.com/api/v3/coins/markets?vs_currency=usd&ids={}&sparkline=true&price_change_percentage=24h",
        ids.join(",")
    );
    let body = get_text(http, &url, "application/json").await?;
    parse_coin_markets(&body)
}

// ---- Frankfurter -----------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct FxSeries {
    pub rates: std::collections::BTreeMap<String, std::collections::BTreeMap<String, f64>>,
}

pub fn parse_fx_series(body: &str) -> Result<FxSeries, CardError> {
    parse_json(body, "api.frankfurter.dev")
}

async fn fx_series(
    http: &reqwest::Client,
    pair: &str,
    today: NaiveDate,
) -> Result<FxSeries, CardError> {
    let (base, quote) = pair.split_at(3);
    let start = today - Duration::days(35);
    let url = format!("https://api.frankfurter.dev/v1/{start}..?base={base}&symbols={quote}");
    get_json(http, &url).await
}

// ---- Finnhub and Alpha Vantage ---------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct FinnhubQuote {
    pub c: Option<f64>,
    pub d: Option<f64>,
    pub dp: Option<f64>,
    pub h: Option<f64>,
    pub l: Option<f64>,
    pub o: Option<f64>,
    pub pc: Option<f64>,
    pub t: Option<i64>,
}

pub fn parse_finnhub_quote(body: &str) -> Result<FinnhubQuote, CardError> {
    let q: FinnhubQuote = parse_json(body, "finnhub.io")?;
    // An unknown symbol is all zeros.
    if q.c.unwrap_or(0.0) == 0.0 && q.pc.unwrap_or(0.0) == 0.0 {
        return Err(CardError::NotFound("no quote for that symbol".into()));
    }
    Ok(q)
}

async fn finnhub_quote(
    http: &reqwest::Client,
    key: &str,
    symbol: &str,
) -> Result<FinnhubQuote, CardError> {
    let mut url = url::Url::parse("https://finnhub.io/api/v1/quote")
        .map_err(|e| CardError::source(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("symbol", symbol)
        .append_pair("token", key);
    let body = get_text(http, url.as_str(), "application/json").await?;
    parse_finnhub_quote(&body)
}

/// One day's bar: (date, open, high, low, close).
pub type DailyBar = (String, f64, f64, f64, f64);

/// Daily bars, oldest first.
pub fn parse_alphavantage_daily(body: &str) -> Result<Vec<DailyBar>, CardError> {
    let v: Value = parse_json(body, "www.alphavantage.co")?;
    if let Some(note) = v.get("Note").or_else(|| v.get("Information")) {
        let _ = note;
        return Err(CardError::RateLimited("Alpha Vantage".into()));
    }
    if v.get("Error Message").is_some() {
        return Err(CardError::NotFound(
            "Alpha Vantage doesn't know that symbol".into(),
        ));
    }
    let series = v["Time Series (Daily)"]
        .as_object()
        .ok_or_else(|| CardError::source("www.alphavantage.co sent no daily series"))?;
    let field = |d: &Value, k: &str| d[k].as_str().and_then(|s| s.parse::<f64>().ok());
    let mut rows: Vec<_> = series
        .iter()
        .filter_map(|(date, d)| {
            Some((
                date.clone(),
                field(d, "1. open")?,
                field(d, "2. high")?,
                field(d, "3. low")?,
                field(d, "4. close")?,
            ))
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(rows)
}

async fn alphavantage_daily(
    http: &reqwest::Client,
    key: &str,
    symbol: &str,
) -> Result<Vec<DailyBar>, CardError> {
    let mut url = url::Url::parse("https://www.alphavantage.co/query")
        .map_err(|e| CardError::source(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("function", "TIME_SERIES_DAILY")
        .append_pair("symbol", symbol)
        .append_pair("outputsize", "compact")
        .append_pair("apikey", key);
    let body = get_text(http, url.as_str(), "application/json").await?;
    parse_alphavantage_daily(&body)
}

// ---- prepare / validate ----------------------------------------------------------

/// Fills in crypto ids (CoinGecko search), keeping ids already known.
pub async fn prepare(
    mut c: MarketsConfig,
    http: &reqwest::Client,
) -> Result<MarketsConfig, CardError> {
    for s in &mut c.symbols {
        if s.kind == SymbolKind::Crypto && s.id.is_none() {
            let hits = search_coins(http, &s.symbol).await?;
            let hit = pick_coin(&s.symbol, &hits).ok_or_else(|| {
                CardError::NotFound(format!("CoinGecko doesn't know the coin {}", s.symbol))
            })?;
            s.id = Some(hit.id.clone());
            if s.label.is_none() {
                s.label = Some(hit.name.clone());
            }
        }
        if s.kind == SymbolKind::Index
            && s.label.is_none()
            && let Some((_, name)) = index_proxy(&s.symbol)
        {
            s.label = Some(name.to_owned());
        }
    }
    Ok(c)
}

// ---- the card --------------------------------------------------------------------

fn round(v: Option<f64>, places: i32) -> Option<f64> {
    let f = 10f64.powi(places);
    v.filter(|x| x.is_finite()).map(|x| (x * f).round() / f)
}

fn quote_base(s: &Symbol) -> serde_json::Map<String, Value> {
    let mut q = serde_json::Map::new();
    q.insert("symbol".into(), json!(s.symbol));
    q.insert("kind".into(), json!(s.kind));
    q.insert(
        "label".into(),
        json!(s.label.clone().unwrap_or_else(|| s.symbol.clone())),
    );
    q
}

fn previous_quote<'a>(previous: Option<&'a Value>, symbol: &str) -> Option<&'a Value> {
    previous?["quotes"]
        .as_array()?
        .iter()
        .find(|q| q["symbol"] == symbol)
}

fn crypto_quote(s: &Symbol, m: Option<&CoinMarket>) -> Value {
    let mut q = quote_base(s);
    q.insert("source".into(), json!("coingecko"));
    let Some(m) = m else {
        q.insert("error".into(), json!("no data from CoinGecko"));
        return Value::Object(q);
    };
    let price = m.current_price;
    let places = if price.unwrap_or(0.0) < 1.0 { 6 } else { 2 };
    q.insert("price".into(), json!(round(price, places)));
    q.insert("change".into(), json!(round(m.price_change_24h, places)));
    q.insert(
        "change_pct".into(),
        json!(round(m.price_change_percentage_24h, 2)),
    );
    q.insert("high".into(), json!(round(m.high_24h, places)));
    q.insert("low".into(), json!(round(m.low_24h, places)));
    q.insert(
        "prev_close".into(),
        json!(round(
            price.zip(m.price_change_24h).map(|(p, c)| p - c),
            places
        )),
    );
    q.insert("currency".into(), json!("USD"));
    q.insert("time".into(), json!(m.last_updated));
    q.insert("change_basis".into(), json!("24h"));
    let spark: Vec<f64> = m
        .sparkline_in_7d
        .as_ref()
        .map(|s| thin_out(&s.price, 84))
        .unwrap_or_default();
    q.insert("spark".into(), json!(spark));
    q.insert("spark_kind".into(), json!("7d"));
    Value::Object(q)
}

/// At most `n` points, evenly picked, keeping the last.
fn thin_out(points: &[f64], n: usize) -> Vec<f64> {
    if points.len() <= n || n < 2 {
        return points.iter().map(|p| (p * 1e6).round() / 1e6).collect();
    }
    let step = (points.len() - 1) as f64 / (n - 1) as f64;
    (0..n)
        .map(|i| points[((i as f64) * step).round() as usize])
        .map(|p| (p * 1e6).round() / 1e6)
        .collect()
}

fn fx_quote(s: &Symbol, series: Result<&FxSeries, &CardError>) -> Value {
    let mut q = quote_base(s);
    q.insert("source".into(), json!("frankfurter"));
    q.insert("currency".into(), json!(&s.symbol[3..]));
    let series = match series {
        Ok(series) => series,
        Err(e) => {
            q.insert("error".into(), json!(e.to_string()));
            return Value::Object(q);
        }
    };
    let quote = &s.symbol[3..];
    let points: Vec<(String, f64)> = series
        .rates
        .iter()
        .filter_map(|(d, r)| Some((d.clone(), *r.get(quote)?)))
        .collect();
    let last = points.last().map(|p| p.1);
    let prev = points.len().checked_sub(2).map(|i| points[i].1);
    q.insert("price".into(), json!(round(last, 4)));
    q.insert(
        "change".into(),
        json!(round(last.zip(prev).map(|(a, b)| a - b), 4)),
    );
    q.insert(
        "change_pct".into(),
        json!(round(last.zip(prev).map(|(a, b)| (a - b) / b * 100.0), 2)),
    );
    q.insert("prev_close".into(), json!(round(prev, 4)));
    q.insert("time".into(), json!(points.last().map(|p| p.0.clone())));
    q.insert("change_basis".into(), json!("day"));
    let spark: Vec<f64> = points.iter().map(|p| p.1).collect();
    q.insert("spark".into(), json!(thin_out(&spark, 30)));
    q.insert("spark_kind".into(), json!("30d"));
    Value::Object(q)
}

/// A stock or index quote. Uses Finnhub when there's a key, else Alpha
/// Vantage's daily closes (kept from the previous refresh unless due).
#[allow(clippy::too_many_arguments)]
async fn equity_quote(
    s: &Symbol,
    ctx: &Context<'_>,
    previous: Option<&Value>,
    same_period: bool,
    av_due: bool,
) -> Value {
    let mut q = quote_base(s);
    q.insert("currency".into(), json!("USD"));
    let (ticker, proxy) = match (s.kind, index_proxy(&s.symbol)) {
        (SymbolKind::Index, Some((etf, name))) => (etf.to_owned(), Some((etf, name))),
        _ => (s.symbol.trim_start_matches('^').to_owned(), None),
    };
    if let Some((etf, name)) = proxy {
        q.insert("proxy".into(), json!(etf));
        q.insert(
            "proxy_note".into(),
            json!(format!("{name} shown through the {etf} ETF")),
        );
    } else if s.kind == SymbolKind::Index {
        q.insert(
            "error".into(),
            json!("index values aren't available from free sources; add an ETF that tracks it"),
        );
        return Value::Object(q);
    }
    let prev = previous_quote(previous, &s.symbol);
    if let Some(key) = ctx.keys.finnhub.as_deref() {
        q.insert("source".into(), json!("finnhub"));
        match finnhub_quote(ctx.http, key, &ticker).await {
            Ok(f) => {
                q.insert("price".into(), json!(round(f.c, 2)));
                q.insert("change".into(), json!(round(f.d, 2)));
                q.insert("change_pct".into(), json!(round(f.dp, 2)));
                q.insert("open".into(), json!(round(f.o, 2)));
                q.insert("high".into(), json!(round(f.h, 2)));
                q.insert("low".into(), json!(round(f.l, 2)));
                q.insert("prev_close".into(), json!(round(f.pc, 2)));
                q.insert("change_basis".into(), json!("day"));
                let when = f.t.and_then(|t| Utc.timestamp_opt(t, 0).single());
                q.insert("time".into(), json!(when.map(|t| t.to_rfc3339())));
                // The intraday line: this period's earlier polls plus this one.
                let mut line: Vec<(i64, f64)> = if same_period {
                    prev.and_then(|p| p["intraday"].as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|p| Some((p[0].as_i64()?, p[1].as_f64()?)))
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if let (Some(t), Some(c)) = (f.t, f.c)
                    && line.last().is_none_or(|l| l.0 < t)
                    && nyse::session(ctx.now) != Session::Closed
                {
                    line.push((t, c));
                }
                if line.len() > INTRADAY_POINTS {
                    line.drain(..line.len() - INTRADAY_POINTS);
                }
                let mut spark: Vec<f64> = f.pc.into_iter().collect();
                spark.extend(line.iter().map(|p| p.1));
                q.insert("intraday".into(), json!(line));
                q.insert("spark".into(), json!(spark));
                q.insert("spark_kind".into(), json!("intraday"));
            }
            Err(e) => {
                q.insert("error".into(), json!(e.to_string()));
            }
        }
        return Value::Object(q);
    }
    if let Some(key) = ctx.keys.alphavantage.as_deref() {
        q.insert("source".into(), json!("alphavantage"));
        let keep = prev.filter(|p| p["price"].is_number() && same_period && !av_due);
        if let Some(p) = keep {
            return p.clone();
        }
        match alphavantage_daily(ctx.http, key, &ticker).await {
            Ok(rows) if !rows.is_empty() => {
                let last = &rows[rows.len() - 1];
                let prev_close = rows.len().checked_sub(2).map(|i| rows[i].4);
                q.insert("price".into(), json!(round(Some(last.4), 2)));
                q.insert("open".into(), json!(round(Some(last.1), 2)));
                q.insert("high".into(), json!(round(Some(last.2), 2)));
                q.insert("low".into(), json!(round(Some(last.3), 2)));
                q.insert("prev_close".into(), json!(round(prev_close, 2)));
                q.insert(
                    "change".into(),
                    json!(round(prev_close.map(|p| last.4 - p), 2)),
                );
                q.insert(
                    "change_pct".into(),
                    json!(round(prev_close.map(|p| (last.4 - p) / p * 100.0), 2)),
                );
                q.insert("time".into(), json!(last.0));
                q.insert("change_basis".into(), json!("day"));
                let closes: Vec<f64> = rows.iter().rev().take(30).rev().map(|r| r.4).collect();
                q.insert("spark".into(), json!(closes));
                q.insert("spark_kind".into(), json!("30d"));
            }
            Ok(_) => {
                q.insert("error".into(), json!("no data"));
            }
            Err(e) => {
                // Keep the last good quote when the daily budget runs out.
                if let Some(p) = prev.filter(|p| p["price"].is_number()) {
                    return p.clone();
                }
                q.insert("error".into(), json!(e.to_string()));
            }
        }
        return Value::Object(q);
    }
    q.insert("error".into(), json!("needs_key"));
    q.insert(
        "error_text".into(),
        json!("Stock quotes need a free Finnhub or Alpha Vantage key (Settings > Dashboard data)"),
    );
    Value::Object(q)
}

/// Quotes for every symbol (used by the card and to validate symbols).
pub async fn quotes(
    symbols: &[Symbol],
    ctx: &Context<'_>,
    previous: Option<&Value>,
    same_period: bool,
    av_due: bool,
) -> Vec<Value> {
    let coins: Vec<&str> = symbols
        .iter()
        .filter(|s| s.kind == SymbolKind::Crypto)
        .filter_map(|s| s.id.as_deref())
        .collect();
    let markets = if coins.is_empty() {
        Ok(Vec::new())
    } else {
        coin_markets(ctx.http, &coins).await
    };
    let today = nyse::ny_date(ctx.now);
    let mut out = Vec::with_capacity(symbols.len());
    for s in symbols {
        let q = match s.kind {
            SymbolKind::Crypto => match &markets {
                Ok(m) => crypto_quote(s, m.iter().find(|m| Some(m.id.as_str()) == s.id.as_deref())),
                Err(e) => {
                    // Keep the last good numbers when CoinGecko is busy.
                    if let Some(p) =
                        previous_quote(previous, &s.symbol).filter(|p| p["price"].is_number())
                    {
                        p.clone()
                    } else {
                        let mut q = quote_base(s);
                        q.insert("error".into(), json!(e.to_string()));
                        Value::Object(q)
                    }
                }
            },
            SymbolKind::Fx => {
                let series = fx_series(ctx.http, &s.symbol, today).await;
                fx_quote(s, series.as_ref())
            }
            SymbolKind::Stock | SymbolKind::Index => {
                equity_quote(s, ctx, previous, same_period, av_due).await
            }
        };
        out.push(q);
    }
    out
}

fn session_text(session: Session, trading_today: bool) -> &'static str {
    match session {
        Session::Pre => "Pre-market",
        Session::Open => "Markets open",
        Session::After => "After hours",
        Session::Closed if trading_today => "Markets closed",
        Session::Closed => "Markets closed today",
    }
}

fn signed(v: f64, places: usize) -> String {
    let s = num(v.abs(), places);
    if v > 0.0 {
        format!("+{s}")
    } else if v < 0.0 {
        format!("−{s}")
    } else {
        s
    }
}

pub fn card_html(data: &Value) -> String {
    let rows: Vec<Vec<String>> = data["quotes"]
        .as_array()
        .map(|qs| {
            qs.iter()
                .map(|q| {
                    let price = q["price"].as_f64();
                    let places = if price.unwrap_or(0.0) < 1.0 { 4 } else { 2 };
                    let error = q["error_text"].as_str().or_else(|| q["error"].as_str());
                    vec![
                        format!(
                            "<strong>{}</strong> {}",
                            esc(q["symbol"].as_str().unwrap_or("")),
                            esc(q["label"].as_str().unwrap_or(""))
                        ),
                        match (price, error) {
                            (Some(p), _) => num(p, places),
                            (None, Some(e)) => esc(e),
                            _ => "–".into(),
                        },
                        q["change"]
                            .as_f64()
                            .map_or_else(String::new, |c| signed(c, places)),
                        q["change_pct"]
                            .as_f64()
                            .map_or_else(String::new, |c| format!("{}%", signed(c, 2))),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = format!(
        "<p><strong>{}</strong>. {}</p>",
        esc(data["session_text"].as_str().unwrap_or("")),
        esc(DISCLAIMER)
    );
    out.push_str(&table(&["Symbol", "Last", "Change", "%"], &rows));
    let mut notes = Vec::new();
    for q in data["quotes"].as_array().into_iter().flatten() {
        if let Some(n) = q["proxy_note"].as_str() {
            notes.push(esc(n));
        }
    }
    if !notes.is_empty() {
        out.push_str(&format!("<p><small>{}.</small></p>", notes.join(". ")));
    }
    let sources: Vec<String> = data["attribution"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            link(
                a["url"].as_str().unwrap_or(""),
                a["text"].as_str().unwrap_or(""),
            )
        })
        .collect();
    out.push_str(&format!(
        "<p><small>Updated {}. {}.</small></p>",
        esc(data["updated_text"].as_str().unwrap_or("")),
        sources.join(" · ")
    ));
    out
}

pub async fn refresh(c: &MarketsConfig, ctx: &Context<'_>) -> Result<Refresh, CardError> {
    let now = ctx.now;
    let equities = c
        .symbols
        .iter()
        .any(|s| matches!(s.kind, SymbolKind::Stock | SymbolKind::Index));
    let session = nyse::session(now);
    let period = if equities {
        nyse::trading_day(now)
    } else {
        nyse::ny_date(now)
    };
    let previous = ctx
        .previous
        .filter(|(p, _)| *p == period.to_string())
        .map(|(_, d)| d);
    let same_period = previous.is_some();
    let was_final = previous.is_some_and(|d| d["final"] == true);
    // After today's close (plus time for the last prints to settle), the
    // day's numbers are final.
    let (_, close) = nyse::session_times(period);
    let trading_today = nyse::is_trading_day(nyse::ny_date(now));
    let is_final = equities && now >= close + Duration::minutes(10);
    // Alpha Vantage's daily budget: once per period, and once after the close.
    let av_due = !same_period || (is_final && !was_final);
    let quotes = quotes(&c.symbols, ctx, previous, same_period, av_due).await;
    if quotes.iter().all(|q| q.get("error").is_some())
        && quotes.iter().all(|q| q["error"] != "needs_key")
    {
        let first = quotes[0]["error"].as_str().unwrap_or("no data").to_owned();
        return Err(CardError::source(first));
    }
    let mut attribution = Vec::new();
    let has = |k: SymbolKind| c.symbols.iter().any(|s| s.kind == k);
    if has(SymbolKind::Crypto) {
        attribution.push(
            json!({"text": "Data provided by CoinGecko", "url": "https://www.coingecko.com/"}),
        );
    }
    if has(SymbolKind::Fx) {
        attribution.push(json!({"text": "ECB reference rates via Frankfurter", "url": "https://frankfurter.dev/"}));
    }
    if equities && ctx.keys.finnhub.is_some() {
        attribution.push(json!({"text": "Stock data by Finnhub", "url": "https://finnhub.io/"}));
    } else if equities && ctx.keys.alphavantage.is_some() {
        attribution.push(
            json!({"text": "Stock data by Alpha Vantage", "url": "https://www.alphavantage.co/"}),
        );
    }
    let ny_now = now.with_timezone(&chrono_tz::America::New_York);
    let updated_text = format!("{} ET", ny_now.format("%-I:%M %p"));
    let data = json!({
        "date": period.to_string(),
        "session": session,
        "session_text": session_text(session, trading_today),
        "final": is_final,
        "as_of": now.to_rfc3339(),
        "updated_text": updated_text,
        "quotes": quotes,
        "disclaimer": DISCLAIMER,
        "attribution": attribution,
    });
    let headline: Vec<String> = data["quotes"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3)
        .filter_map(|q| {
            Some(format!(
                "{} {}%",
                q["symbol"].as_str()?,
                signed(q["change_pct"].as_f64()?, 2)
            ))
        })
        .collect();
    let lead = if is_final {
        "Markets at the close"
    } else {
        "Markets"
    };
    let title = if headline.is_empty() {
        format!("{lead}, {}", period.format("%a %b %-d"))
    } else {
        format!("{lead}: {}", headline.join(", "))
    };
    let html = card_html(&data);
    let start = if equities {
        nyse::premarket_start(period)
    } else {
        nyse::premarket_start(period) - Duration::hours(4)
    };
    let expires_at = if equities {
        nyse::card_expiry(period)
    } else {
        start + Duration::days(1)
    };
    let notable = c.close_post && is_final && !was_final && same_period;
    let next_check = {
        let base = match session {
            Session::Open => now + Duration::minutes(15),
            Session::Pre | Session::After => now + Duration::minutes(30),
            Session::Closed if !equities || has(SymbolKind::Crypto) || has(SymbolKind::Fx) => {
                now + Duration::minutes(30)
            }
            Session::Closed => {
                let mut d = nyse::ny_date(now);
                if !(nyse::is_trading_day(d) && now < nyse::premarket_start(d)) {
                    d = nyse::next_trading_day(d);
                }
                nyse::premarket_start(d) + Duration::minutes(5)
            }
        };
        // Never miss the close update, nor the next card.
        let mut next = base;
        if equities && !is_final && now < close + Duration::minutes(10) {
            next = next.min(close + Duration::minutes(11));
        }
        next.min(expires_at + Duration::minutes(2))
    };
    Ok(Refresh {
        items: vec![CardItem {
            guid: format!("markets:{period}"),
            card_type: "markets".into(),
            period: period.to_string(),
            title,
            html,
            url: "https://www.coingecko.com/".into(),
            data,
            expires_at,
            published: start.min(now),
            notable,
        }],
        complete_types: vec!["markets".into()],
        next_check,
    })
}

/// Checks symbols for the add form: each with its quote or why not.
pub async fn validate(
    symbols: Vec<Symbol>,
    http: &reqwest::Client,
    keys: &Keys,
    now: DateTime<Utc>,
) -> Result<Vec<Value>, CardError> {
    let mut prepared = Vec::new();
    for s in symbols {
        let config = crate::CardConfig::Markets(MarketsConfig {
            symbols: vec![s.clone()],
            close_post: false,
        })
        .validated()?;
        let crate::CardConfig::Markets(mut m) = config else {
            unreachable!()
        };
        let one = m.symbols.remove(0);
        prepared.push(
            match prepare(
                MarketsConfig {
                    symbols: vec![one.clone()],
                    close_post: false,
                },
                http,
            )
            .await
            {
                Ok(mut p) => Ok(p.symbols.remove(0)),
                Err(e) => Err((one, e)),
            },
        );
    }
    let ctx = Context {
        http,
        now,
        keys,
        secret: None,
        previous: None,
    };
    let mut out = Vec::new();
    for p in prepared {
        match p {
            Ok(s) => {
                let q = quotes(std::slice::from_ref(&s), &ctx, None, false, true).await;
                let mut q = q.into_iter().next().unwrap_or_default();
                q["ok"] = json!(q.get("error").is_none());
                q["id"] = json!(s.id);
                out.push(q);
            }
            Err((s, e)) => out.push(json!({
                "symbol": s.symbol, "kind": s.kind, "ok": false, "error": e.to_string(),
            })),
        }
    }
    Ok(out)
}
