//! Price tracker: reads a product's price and availability and posts when
//! it drops (any drop, to a target, by a percentage) or comes back in
//! stock, keeping a price history for a chart.
//!
//! Where the price comes from, in order:
//!
//! 1. Shopify: a `/products/<handle>` address is read from the store's
//!    public product JSON (`/products/<handle>.json`).
//! 2. Amazon with the user's own Keepa key (a paid service): Keepa's API.
//! 3. The page itself: schema.org JSON-LD `Product`/`offers`, then
//!    microdata (`itemprop="price"`), then OpenGraph/product meta tags
//!    (`product:price:amount`), then Amazon's own price markup.
//!
//! Sluice fetches pages as itself (see [`crate::http`]). Many large stores
//! answer automated requests with a robot check or a bot wall (Cloudflare,
//! PerimeterX, Akamai): those checks fail with [`EventError::Blocked`],
//! naming the store and the last known price. Sluice never tries to get
//! around them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::html::{esc, link, money, num};
use crate::http::{self, Request, host_of};
use crate::page::fetch_html;
use crate::{Context, EventError, EventItem, PriceConfig, Refresh};

/// Most points kept in the history.
const MAX_POINTS: usize = 400;

/// What a product page says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Offer {
    pub title: Option<String>,
    pub price: Option<f64>,
    pub currency: Option<String>,
    /// `None` when the page doesn't say.
    pub available: Option<bool>,
    pub image: Option<String>,
    /// Where the price was found: `json-ld`, `microdata`, `meta`,
    /// `shopify`, `amazon`, `keepa`.
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
}

/// What a check remembers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PriceState {
    #[serde(default)]
    pub history: Vec<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// When the tracker started (the tracker post's date).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

impl PriceState {
    pub fn last_price(&self) -> Option<(f64, &str)> {
        self.history
            .iter()
            .rev()
            .find_map(|p| p.price.map(|v| (v, p.at.as_str())))
    }
    fn last_available(&self) -> Option<bool> {
        self.history.iter().rev().find_map(|p| p.available)
    }
}

// ---- reading prices ------------------------------------------------------------

/// A price from JSON (`129.99`, `"1,299.00"`, `"€ 19,99"`).
pub fn parse_price(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => parse_price_text(s),
        _ => None,
    }
    .filter(|p| p.is_finite() && *p >= 0.0)
}

/// A price from text, with `,` or `.` as the decimal separator.
pub fn parse_price_text(s: &str) -> Option<f64> {
    let t: String = s
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' ' | '\u{a0}' | '\''))
        .filter(|c| !matches!(c, ' ' | '\u{a0}' | '\''))
        .collect();
    if t.is_empty() {
        return None;
    }
    let last_dot = t.rfind('.');
    let last_comma = t.rfind(',');
    let normal = match (last_dot, last_comma) {
        // 1.299,99 → comma is the decimal point
        (Some(d), Some(c)) if c > d => t.replace('.', "").replace(',', "."),
        (Some(_), Some(_)) => t.replace(',', ""),
        // 19,99 (two decimals) vs 1,299 (thousands)
        (None, Some(c)) if t.len() - c - 1 == 2 => t.replace(',', "."),
        (None, Some(_)) => t.replace(',', ""),
        _ => t,
    };
    normal.trim_end_matches('.').parse().ok()
}

/// schema.org availability (`https://schema.org/InStock`, `InStock`,
/// `in stock`) as in stock or not.
pub fn parse_availability(s: &str) -> Option<bool> {
    let s = s
        .rsplit('/')
        .next()
        .unwrap_or(s)
        .to_ascii_lowercase()
        .replace([' ', '_', '-'], "");
    match s.as_str() {
        "instock"
        | "limitedavailability"
        | "onlineonly"
        | "instoreonly"
        | "presale"
        | "available" => Some(true),
        "outofstock" | "soldout" | "discontinued" | "preorder" | "backorder" | "unavailable"
        | "oos" => Some(false),
        _ => None,
    }
}

fn is_type(v: &Value, name: &str) -> bool {
    match v.get("@type") {
        Some(Value::String(t)) => t.eq_ignore_ascii_case(name) || t.ends_with(&format!("/{name}")),
        Some(Value::Array(ts)) => ts
            .iter()
            .any(|t| t.as_str().is_some_and(|t| t.eq_ignore_ascii_case(name))),
        _ => false,
    }
}

fn collect_products<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    match v {
        Value::Array(items) => items.iter().for_each(|i| collect_products(i, out)),
        Value::Object(map) => {
            if is_type(v, "Product")
                || is_type(v, "ProductGroup")
                || (map.contains_key("offers") && map.contains_key("name"))
            {
                out.push(v);
            }
            for key in ["@graph", "mainEntity", "itemListElement", "hasVariant"] {
                if let Some(inner) = map.get(key) {
                    collect_products(inner, out);
                }
            }
        }
        _ => {}
    }
}

fn first_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Value::Array(a) => a.iter().find_map(|x| first_str(Some(x))),
        Value::Object(o) => first_str(
            o.get("url")
                .or_else(|| o.get("@id"))
                .or_else(|| o.get("name")),
        ),
        _ => None,
    }
}

/// The best offer of a schema.org Product: the lowest priced in stock.
fn offer_of(product: &Value) -> Option<Offer> {
    let offers = product.get("offers")?;
    let list: Vec<&Value> = match offers {
        Value::Array(a) => a.iter().collect(),
        o => vec![o],
    };
    let mut best: Option<Offer> = None;
    for o in list {
        let price = o
            .get("price")
            .and_then(parse_price)
            .or_else(|| o.get("lowPrice").and_then(parse_price))
            .or_else(|| o.pointer("/priceSpecification/price").and_then(parse_price))
            .or_else(|| {
                o.pointer("/priceSpecification/0/price")
                    .and_then(parse_price)
            });
        let currency = o
            .get("priceCurrency")
            .or_else(|| o.pointer("/priceSpecification/priceCurrency"))
            .and_then(Value::as_str)
            .map(str::to_ascii_uppercase);
        let available = o
            .get("availability")
            .and_then(|a| first_str(Some(a)))
            .and_then(|a| parse_availability(&a));
        let candidate = Offer {
            price,
            currency,
            available,
            ..Offer::default()
        };
        let better = match &best {
            None => true,
            Some(b) => {
                let in_stock = |x: &Offer| x.available != Some(false);
                (in_stock(&candidate) && !in_stock(b))
                    || (in_stock(&candidate) == in_stock(b)
                        && candidate.price.unwrap_or(f64::MAX) < b.price.unwrap_or(f64::MAX))
            }
        };
        if better && candidate.price.is_some() {
            best = Some(candidate);
        }
    }
    let mut best = best?;
    best.title = first_str(product.get("name"));
    best.image = first_str(product.get("image"));
    Some(best)
}

/// The product offer in a page's JSON-LD.
pub fn from_json_ld(doc: &scraper::Html) -> Option<Offer> {
    let sel = scraper::Selector::parse("script[type='application/ld+json']").ok()?;
    let mut products = Vec::new();
    let parsed: Vec<Value> = doc
        .select(&sel)
        .filter_map(|s| {
            let text = s.text().collect::<String>();
            serde_json::from_str(text.trim()).ok()
        })
        .collect();
    for v in &parsed {
        collect_products(v, &mut products);
    }
    products.iter().find_map(|p| offer_of(p)).map(|mut o| {
        o.source = "json-ld".into();
        o
    })
}

fn attr_of(doc: &scraper::Html, css: &str, attrs: &[&str]) -> Option<String> {
    let sel = scraper::Selector::parse(css).ok()?;
    doc.select(&sel).find_map(|el| {
        attrs
            .iter()
            .find_map(|a| el.value().attr(a).map(str::to_owned))
            .or_else(|| Some(el.text().collect::<String>()))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
}

/// Microdata: `itemprop="price"` and friends.
pub fn from_microdata(doc: &scraper::Html) -> Option<Offer> {
    let price = attr_of(doc, "[itemprop=price]", &["content", "value"])
        .and_then(|p| parse_price_text(&p))?;
    Some(Offer {
        title: attr_of(
            doc,
            "[itemtype*='schema.org/Product'] [itemprop=name]",
            &["content"],
        ),
        price: Some(price),
        currency: attr_of(doc, "[itemprop=priceCurrency]", &["content"])
            .map(|c| c.to_ascii_uppercase()),
        available: attr_of(doc, "[itemprop=availability]", &["href", "content"])
            .and_then(|a| parse_availability(&a)),
        image: attr_of(
            doc,
            "[itemtype*='schema.org/Product'] [itemprop=image]",
            &["src", "content", "href"],
        ),
        source: "microdata".into(),
    })
}

fn meta(doc: &scraper::Html, names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| {
        attr_of(doc, &format!("meta[property='{n}']"), &["content"])
            .or_else(|| attr_of(doc, &format!("meta[name='{n}']"), &["content"]))
    })
}

/// OpenGraph and product meta tags.
pub fn from_meta(doc: &scraper::Html) -> Option<Offer> {
    let price = meta(
        doc,
        &[
            "product:price:amount",
            "og:price:amount",
            "product:sale_price:amount",
        ],
    )
    .and_then(|p| parse_price_text(&p))?;
    Some(Offer {
        title: meta(doc, &["og:title"]),
        price: Some(price),
        currency: meta(doc, &["product:price:currency", "og:price:currency"])
            .map(|c| c.to_ascii_uppercase()),
        available: meta(doc, &["product:availability", "og:availability"])
            .and_then(|a| parse_availability(&a)),
        image: meta(doc, &["og:image"]),
        source: "meta".into(),
    })
}

pub fn is_amazon(url: &str) -> bool {
    let host = host_of(url);
    host.starts_with("amazon.") || host.contains(".amazon.") || host == "a.co" || host == "amzn.to"
}

fn amazon_currency(url: &str) -> &'static str {
    let host = host_of(url);
    match host
        .trim_start_matches("smile.")
        .trim_start_matches("amazon.")
    {
        "co.uk" => "GBP",
        "de" | "fr" | "it" | "es" | "nl" | "ie" | "com.be" => "EUR",
        "ca" => "CAD",
        "com.au" => "AUD",
        "co.jp" => "JPY",
        "in" => "INR",
        "com.mx" => "MXN",
        _ => "USD",
    }
}

/// Amazon's own markup: the "price to pay" block and the availability box.
pub fn from_amazon(doc: &scraper::Html, url: &str) -> Option<Offer> {
    let price = [
        "#corePrice_feature_div .priceToPay .a-offscreen",
        ".priceToPay .a-offscreen",
        "#corePriceDisplay_desktop_feature_div .a-price .a-offscreen",
        "#corePrice_feature_div .a-price .a-offscreen",
        "#priceblock_ourprice",
        "#priceblock_dealprice",
        "#price_inside_buybox",
    ]
    .iter()
    .find_map(|css| attr_of(doc, css, &[]).and_then(|t| parse_price_text(&t)));
    let availability = attr_of(doc, "#availability", &[]).map(|t| t.to_lowercase());
    let available = availability.as_deref().map(|a| {
        !(a.contains("unavailable") || a.contains("out of stock") || a.contains("not available"))
            && (a.contains("in stock") || a.contains("left in stock") || a.contains("available"))
    });
    if price.is_none() && available != Some(false) {
        return None;
    }
    Some(Offer {
        title: attr_of(doc, "#productTitle", &[]),
        price,
        currency: Some(amazon_currency(url).to_owned()),
        available: if price.is_none() {
            Some(false)
        } else {
            available
        },
        image: attr_of(doc, "#landingImage", &["data-old-hires", "src"]),
        source: "amazon".into(),
    })
}

/// Reads the offer from a product page.
pub fn from_html(html: &str, url: &str) -> Option<Offer> {
    let doc = scraper::Html::parse_document(html);
    let mut offer = if is_amazon(url) {
        from_amazon(&doc, url).or_else(|| from_json_ld(&doc))
    } else {
        from_json_ld(&doc)
            .or_else(|| from_microdata(&doc))
            .or_else(|| from_meta(&doc))
    }?;
    // Fill gaps from the other sources.
    if offer.title.is_none() {
        offer.title = meta(&doc, &["og:title"]).or_else(|| attr_of(&doc, "title", &[]));
    }
    if offer.image.is_none() {
        offer.image = meta(&doc, &["og:image"]);
    }
    if offer.currency.is_none() {
        offer.currency = meta(&doc, &["product:price:currency", "og:price:currency"]);
    }
    if offer.available.is_none() {
        offer.available = meta(&doc, &["product:availability", "og:availability"])
            .and_then(|a| parse_availability(&a));
    }
    offer.title = offer
        .title
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .map(|t| t.trim_start_matches("Amazon.com: ").to_owned());
    Some(offer)
}

/// Whether Amazon answered with its robot check rather than the product.
pub fn amazon_robot_check(status: u16, body: &str) -> bool {
    let head: String = body.chars().take(30_000).collect::<String>().to_lowercase();
    head.contains("/errors/validatecaptcha")
        || head.contains("<title>robot check")
        || head.contains("type the characters you see in this image")
        || head.contains("to discuss automated access to amazon data")
        || head.contains("api-services-support@amazon.com")
        || (status == 503 && head.contains("amazon"))
}

// ---- Shopify ---------------------------------------------------------------------

/// `https://store/products/handle.json` for a Shopify product address.
pub fn shopify_json_url(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let mut segs = u.path_segments()?.filter(|s| !s.is_empty());
    // /products/<handle> or /collections/<c>/products/<handle>
    let parts: Vec<&str> = segs.by_ref().collect();
    let i = parts.iter().position(|s| *s == "products")?;
    let handle = parts
        .get(i + 1)?
        .trim_end_matches(".json")
        .trim_end_matches(".js");
    if handle.is_empty() || parts.len() > i + 2 {
        return None;
    }
    Some(format!(
        "{}://{}/products/{handle}.json",
        u.scheme(),
        u.host_str()?
    ))
}

/// The offer in Shopify's product JSON; `variant` picks one (`?variant=`).
pub fn from_shopify(json: &Value, variant: Option<&str>) -> Option<Offer> {
    let p = json.get("product")?;
    let variants = p.get("variants")?.as_array()?;
    let chosen = variant
        .and_then(|id| {
            variants
                .iter()
                .find(|v| v.get("id").map(|x| x.to_string()) == Some(id.to_owned()))
        })
        .or_else(|| variants.first())?;
    let available = |v: &Value| {
        if let Some(a) = v.get("available").and_then(Value::as_bool) {
            return Some(a);
        }
        let managed = v.get("inventory_management").is_some_and(|m| !m.is_null());
        let continues = v.get("inventory_policy").and_then(Value::as_str) == Some("continue");
        let qty = v.get("inventory_quantity").and_then(Value::as_i64);
        Some(!managed || continues || qty.is_none_or(|q| q > 0))
    };
    Some(Offer {
        title: p.get("title").and_then(Value::as_str).map(|t| {
            let vt = chosen
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Default Title");
            if variant.is_some() && vt != "Default Title" {
                format!("{t} ({vt})")
            } else {
                t.to_owned()
            }
        }),
        price: chosen.get("price").and_then(parse_price),
        currency: chosen
            .get("price_currency")
            .and_then(Value::as_str)
            .map(str::to_owned),
        available: available(chosen),
        image: p
            .pointer("/image/src")
            .and_then(Value::as_str)
            .map(str::to_owned),
        source: "shopify".into(),
    })
}

// ---- Keepa ------------------------------------------------------------------------

/// The ASIN in an Amazon product address.
pub fn amazon_asin(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let segs: Vec<&str> = u.path_segments()?.collect();
    segs.windows(2)
        .find(|w| matches!(w[0], "dp" | "product" | "d") || w[0] == "ASIN")
        .map(|w| w[1])
        .filter(|a| a.len() == 10 && a.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_ascii_uppercase)
}

fn keepa_domain(url: &str) -> Option<u8> {
    Some(match host_of(url).trim_start_matches("amazon.") {
        "com" => 1,
        "co.uk" => 2,
        "de" => 3,
        "fr" => 4,
        "co.jp" => 5,
        "ca" => 6,
        "it" => 8,
        "es" => 9,
        "in" => 10,
        "com.mx" => 11,
        _ => return None,
    })
}

/// The offer in a Keepa `/product?stats=1` answer: Amazon's own price, else
/// the lowest new offer. Keepa prices are in cents; -1 means none.
pub fn from_keepa(json: &Value, url: &str) -> Option<Offer> {
    let p = json.get("products")?.as_array()?.first()?;
    let current = p.pointer("/stats/current")?.as_array()?;
    let at = |i: usize| current.get(i).and_then(Value::as_i64).filter(|v| *v > 0);
    let cents = at(0).or_else(|| at(1));
    Some(Offer {
        title: p.get("title").and_then(Value::as_str).map(str::to_owned),
        price: cents.map(|c| {
            if amazon_currency(url) == "JPY" {
                c as f64
            } else {
                c as f64 / 100.0
            }
        }),
        currency: Some(amazon_currency(url).to_owned()),
        available: Some(cents.is_some()),
        image: None,
        source: "keepa".into(),
    })
}

async fn keepa(ctx: &Context<'_>, key: &str, url: &str) -> Result<Option<Offer>, EventError> {
    let (Some(asin), Some(domain)) = (amazon_asin(url), keepa_domain(url)) else {
        return Ok(None);
    };
    let api =
        format!("https://api.keepa.com/product?key={key}&domain={domain}&asin={asin}&stats=1");
    let got = http::get(
        ctx.http,
        &api,
        &Request {
            accept: "application/json",
            ..Request::default()
        },
    )
    .await?;
    match got.status {
        200 => {}
        401 | 402 => {
            return Err(EventError::source(
                "Keepa refused the key (check it, and that the plan has tokens left)",
            ));
        }
        429 => return Err(EventError::RateLimited("Keepa".into())),
        s => return Err(EventError::source(format!("Keepa answered HTTP {s}"))),
    }
    let json: Value = http::parse_json(&got.body, "Keepa")?;
    Ok(from_keepa(&json, url))
}

// ---- the check --------------------------------------------------------------------

/// Reads the offer at the configured address.
pub async fn read_offer(
    c: &PriceConfig,
    ctx: &Context<'_>,
    last: Option<&PriceState>,
) -> Result<Offer, EventError> {
    let host = host_of(&c.url);
    if let Some(json_url) = shopify_json_url(&c.url) {
        let got = http::get(
            ctx.http,
            &json_url,
            &Request {
                accept: "application/json",
                ..Request::default()
            },
        )
        .await?;
        if got.status == 200
            && let Ok(json) = serde_json::from_str::<Value>(&got.body)
        {
            let variant = url::Url::parse(&c.url).ok().and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| k == "variant")
                    .map(|(_, v)| v.into_owned())
            });
            if let Some(o) = from_shopify(&json, variant.as_deref()) {
                return Ok(o);
            }
        }
    }
    if is_amazon(&c.url)
        && let Some(key) = ctx.keys.keepa.as_deref()
        && let Some(o) = keepa(ctx, key, &c.url).await?
    {
        return Ok(o);
    }
    let last_known = || {
        last.and_then(PriceState::last_price)
            .map(|(p, at)| {
                format!(
                    " Last known price: {} ({}).",
                    money(p, last.and_then(|l| l.currency.as_deref())),
                    at.get(..10).unwrap_or(at)
                )
            })
            .unwrap_or_default()
    };
    let got = match fetch_html(ctx, &c.url).await {
        Err(EventError::Blocked(_)) if is_amazon(&c.url) => {
            return Err(EventError::Blocked(format!(
                "Amazon blocked this check; try again later.{}",
                last_known()
            )));
        }
        Err(EventError::Blocked(m)) => {
            return Err(EventError::Blocked(format!("{m}.{}", last_known())));
        }
        Err(e) => return Err(e),
        Ok(g) => g,
    };
    if is_amazon(&c.url) && amazon_robot_check(got.status, &got.body) {
        return Err(EventError::Blocked(format!(
            "Amazon blocked this check; try again later.{}",
            last_known()
        )));
    }
    from_html(&got.body, &got.url).ok_or_else(|| {
        EventError::NotFound(format!(
            "Sluice found no price on that {host} page (no product data in it; the price may be filled in by JavaScript)"
        ))
    })
}

/// What changed, as reasons to post.
pub fn reasons(c: &PriceConfig, prev: &PriceState, offer: &Offer) -> Vec<String> {
    let mut why = Vec::new();
    let cur = offer.currency.as_deref().or(prev.currency.as_deref());
    if c.notify_back_in_stock
        && prev.last_available() == Some(false)
        && offer.available == Some(true)
    {
        why.push("back_in_stock".to_owned());
    }
    let (Some(now), Some((before, _))) = (offer.price, prev.last_price()) else {
        return why;
    };
    if offer.available == Some(false) || now >= before - 0.005 {
        return why;
    }
    let _ = cur;
    if c.notify_any_drop {
        why.push("drop".to_owned());
    }
    if let Some(pct) = c.drop_percent
        && before > 0.0
        && (before - now) / before * 100.0 >= pct - 1e-9
    {
        why.push("drop_percent".to_owned());
    }
    if let Some(target) = c.target_price
        && now <= target + 1e-9
        && before > target + 1e-9
    {
        why.push("target".to_owned());
    }
    why
}

fn chart_points(state: &PriceState) -> Vec<Value> {
    state
        .history
        .iter()
        .rev()
        .take(120)
        .rev()
        .map(|p| json!({ "at": p.at, "price": p.price, "available": p.available }))
        .collect()
}

fn stats(state: &PriceState) -> Value {
    let prices: Vec<f64> = state.history.iter().filter_map(|p| p.price).collect();
    let low = prices.iter().copied().fold(f64::INFINITY, f64::min);
    let high = prices.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    json!({
        "low": low.is_finite().then_some(low),
        "high": high.is_finite().then_some(high),
        "points": prices.len(),
    })
}

fn data(
    c: &PriceConfig,
    offer: &Offer,
    state: &PriceState,
    previous: Option<f64>,
    reasons: &[String],
    now: &str,
) -> Value {
    json!({
        "url": c.url,
        "title": offer.title.as_ref().or(state.title.as_ref()),
        "image": offer.image.as_ref().or(state.image.as_ref()),
        "price": offer.price,
        "previous_price": previous,
        "currency": offer.currency.as_ref().or(state.currency.as_ref()),
        "available": offer.available,
        "source": offer.source,
        "reasons": reasons,
        "target_price": c.target_price,
        "drop_percent": c.drop_percent,
        "history": chart_points(state),
        "stats": stats(state),
        "since": state.since,
        "checked_at": now,
    })
}

fn availability_text(a: Option<bool>) -> &'static str {
    match a {
        Some(true) => "In stock",
        Some(false) => "Out of stock",
        None => "Availability not shown",
    }
}

/// Builds the posts from the previous state and a fresh offer (no network:
/// tested directly). Returns the items and the new state.
pub fn decide(
    c: &PriceConfig,
    prev: PriceState,
    offer: Offer,
    now: chrono::DateTime<chrono::Utc>,
) -> (Vec<EventItem>, PriceState) {
    let stamp = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let why = reasons(c, &prev, &offer);
    let previous = prev.last_price().map(|(p, _)| p);
    let mut state = prev;
    let changed = state
        .history
        .last()
        .is_none_or(|p| p.price != offer.price || p.available != offer.available);
    let day_old = state
        .history
        .last()
        .and_then(|p| chrono::DateTime::parse_from_rfc3339(&p.at).ok())
        .is_none_or(|t| now.signed_duration_since(t) > chrono::Duration::hours(23));
    if changed || day_old {
        state.history.push(Point {
            at: stamp.clone(),
            price: offer.price,
            available: offer.available,
        });
        if state.history.len() > MAX_POINTS {
            let extra = state.history.len() - MAX_POINTS;
            state.history.drain(..extra);
        }
    }
    state.currency = offer.currency.clone().or(state.currency.take());
    state.title = offer.title.clone().or(state.title.take());
    state.image = offer.image.clone().or(state.image.take());
    state.source = Some(offer.source.clone());
    let first = state.since.is_none();
    if first {
        state.since = Some(stamp.clone());
    }
    let name = state.title.clone().unwrap_or_else(|| host_of(&c.url));
    let cur = state.currency.as_deref();
    let price_text = offer
        .price
        .map(|p| money(p, cur))
        .unwrap_or_else(|| "no price".into());

    let mut items = Vec::new();
    // The tracker: one post, kept up to date.
    let mut html = format!(
        "<p><strong>{}</strong> · {} at {}</p>",
        esc(&price_text),
        availability_text(offer.available),
        link(&c.url, &host_of(&c.url)),
    );
    let st = stats(&state);
    if let (Some(lo), Some(hi)) = (st["low"].as_f64(), st["high"].as_f64())
        && state.history.len() > 1
    {
        html.push_str(&format!(
            "<p>Lowest {} · highest {} since Sluice started watching.</p>",
            money(lo, cur),
            money(hi, cur)
        ));
    }
    let mut rules = Vec::new();
    if c.notify_any_drop {
        rules.push("any drop".to_owned());
    }
    if let Some(t) = c.target_price {
        rules.push(format!("at or below {}", money(t, cur)));
    }
    if let Some(p) = c.drop_percent {
        rules.push(format!("a drop of {}% or more", num(p, 1)));
    }
    if c.notify_back_in_stock {
        rules.push("back in stock".to_owned());
    }
    if !rules.is_empty() {
        html.push_str(&format!("<p>Posts on: {}.</p>", esc(&rules.join(", "))));
    }
    items.push(EventItem {
        guid: "price:tracker".into(),
        item_type: "price".into(),
        title: format!("{name}: {price_text}"),
        html,
        url: c.url.clone(),
        data: data(c, &offer, &state, previous, &[], &stamp),
        published: state
            .since
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map_or(now, |t| t.with_timezone(&chrono::Utc)),
        notable: false,
    });
    if !why.is_empty() {
        let back = why.iter().any(|w| w == "back_in_stock");
        let title = match (back, previous, offer.price) {
            (true, _, _) => format!("Back in stock: {name} at {price_text}"),
            (false, Some(b), Some(p)) => {
                let pct = if b > 0.0 { (b - p) / b * 100.0 } else { 0.0 };
                format!(
                    "Price drop: {name} now {price_text} (was {}, −{}%)",
                    money(b, cur),
                    num(pct, 0)
                )
            }
            _ => format!("Price drop: {name} now {price_text}"),
        };
        let mut html = format!("<p><strong>{}</strong>", esc(&price_text));
        if let (Some(b), false) = (previous, back) {
            html.push_str(&format!(" <del>{}</del>", esc(&money(b, cur))));
        }
        html.push_str(&format!(
            " · {} at {}</p>",
            availability_text(offer.available),
            link(&c.url, &host_of(&c.url))
        ));
        if why.iter().any(|w| w == "target")
            && let Some(t) = c.target_price
        {
            html.push_str(&format!(
                "<p>At or below your target of {}.</p>",
                esc(&money(t, cur))
            ));
        }
        items.push(EventItem {
            guid: format!(
                "price:{}:{}",
                if back { "restock" } else { "drop" },
                now.timestamp()
            ),
            item_type: "price_drop".into(),
            title,
            html,
            url: c.url.clone(),
            data: data(c, &offer, &state, previous, &why, &stamp),
            published: now,
            notable: true,
        });
    }
    (items, state)
}

pub async fn refresh(c: &PriceConfig, ctx: &Context<'_>) -> Result<Refresh, EventError> {
    let prev: PriceState = crate::state_of(ctx);
    let offer = read_offer(c, ctx, Some(&prev)).await?;
    if offer.price.is_none() && offer.available != Some(false) {
        return Err(EventError::NotFound(format!(
            "Sluice found no price on that {} page",
            host_of(&c.url)
        )));
    }
    let title = offer.title.clone();
    let (items, state) = decide(c, prev, offer, ctx.now);
    Ok(Refresh {
        items,
        state: serde_json::to_value(state).unwrap_or_default(),
        next_check: crate::next_check(ctx.now, c.interval_minutes),
        title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_from_text() {
        assert_eq!(parse_price_text("$1,299.99"), Some(1299.99));
        assert_eq!(parse_price_text("1.299,99 €"), Some(1299.99));
        assert_eq!(parse_price_text("19,99"), Some(19.99));
        assert_eq!(parse_price_text("1,299"), Some(1299.0));
        assert_eq!(parse_price_text("USD 120"), Some(120.0));
        assert_eq!(parse_price_text("free"), None);
        assert_eq!(parse_availability("http://schema.org/InStock"), Some(true));
        assert_eq!(
            parse_availability("https://schema.org/OutOfStock"),
            Some(false)
        );
        assert_eq!(parse_availability("in stock"), Some(true));
    }

    #[test]
    fn shopify_and_asin_addresses() {
        assert_eq!(
            shopify_json_url("https://shop.example/collections/new/products/blue-shirt?variant=1")
                .as_deref(),
            Some("https://shop.example/products/blue-shirt.json")
        );
        assert_eq!(shopify_json_url("https://shop.example/products"), None);
        assert_eq!(
            amazon_asin("https://www.amazon.com/Some-Name/dp/B0D1XD1ZV3/ref=sr_1_1").as_deref(),
            Some("B0D1XD1ZV3")
        );
        assert_eq!(
            amazon_asin("https://www.amazon.com/gp/product/B0D1XD1ZV3").as_deref(),
            Some("B0D1XD1ZV3")
        );
    }

    fn cfg() -> PriceConfig {
        PriceConfig {
            url: "https://shop.example/p/1".into(),
            notify_any_drop: false,
            target_price: None,
            drop_percent: None,
            notify_back_in_stock: true,
            interval_minutes: 360,
        }
    }

    fn offer(price: Option<f64>, available: Option<bool>) -> Offer {
        Offer {
            title: Some("Widget".into()),
            price,
            currency: Some("USD".into()),
            available,
            image: None,
            source: "json-ld".into(),
        }
    }

    #[test]
    fn rules() {
        let now = chrono::Utc::now();
        let mut c = cfg();
        let (items, s) = decide(
            &c,
            PriceState::default(),
            offer(Some(100.0), Some(true)),
            now,
        );
        assert_eq!(items.len(), 1, "the first check only starts the tracker");
        assert_eq!(items[0].item_type, "price");

        // No rule for a small drop.
        c.drop_percent = Some(10.0);
        let (items, s) = decide(&c, s, offer(Some(95.0), Some(true)), now);
        assert_eq!(items.len(), 1);
        // 95 → 80 is a 15.8% drop.
        let (items, s) = decide(&c, s, offer(Some(80.0), Some(true)), now);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].item_type, "price_drop");
        assert!(items[1].title.contains("was $95.00"), "{}", items[1].title);
        assert_eq!(items[1].data["reasons"][0], "drop_percent");

        // Target crossing only once.
        c.drop_percent = None;
        c.target_price = Some(75.0);
        let (items, s) = decide(&c, s, offer(Some(74.0), Some(true)), now);
        assert_eq!(items[1].data["reasons"][0], "target");
        let (items, s) = decide(&c, s, offer(Some(73.0), Some(true)), now);
        assert_eq!(items.len(), 1);

        // Out of stock, then back.
        let (items, s) = decide(&c, s, offer(None, Some(false)), now);
        assert_eq!(items.len(), 1);
        let (items, s) = decide(&c, s, offer(Some(73.0), Some(true)), now);
        assert!(items[1].title.starts_with("Back in stock"));
        assert_eq!(s.history.len(), 7);
        assert_eq!(items[0].data["stats"]["low"], 73.0);
    }
}
