//! HTML helpers for the posts' readable body. Every value is escaped;
//! markdown and payload text go through ammonia.

/// Escapes text for HTML content and attribute values.
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A safe link: only http(s) addresses, else just the text.
pub fn link(url: &str, text: &str) -> String {
    if is_web_url(url) {
        format!("<a href=\"{}\">{}</a>", esc(url), esc(text))
    } else {
        esc(text)
    }
}

pub fn is_web_url(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// Markdown (release notes, a message) to sanitised HTML.
pub fn markdown(text: &str) -> String {
    use pulldown_cmark::{Options, Parser, html};
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let mut out = String::new();
    html::push_html(&mut out, Parser::new_ext(text, options));
    clean(&out)
}

/// Sanitises HTML from elsewhere (ammonia's defaults: no scripts, styles
/// or event handlers; links get `rel="noopener noreferrer"`).
pub fn clean(html: &str) -> String {
    ammonia::Builder::default()
        .url_schemes(["http", "https", "mailto"].into_iter().collect())
        .clean(html)
        .to_string()
}

/// Plain text as paragraphs (blank lines) and line breaks.
pub fn paragraphs(text: &str) -> String {
    text.split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let lines: Vec<String> = p.lines().map(esc).collect();
            format!("<p>{}</p>", lines.join("<br>"))
        })
        .collect()
}

/// A two-column table of label/value rows (values already escaped).
pub fn facts(rows: &[(&str, String)]) -> String {
    let mut out = String::from("<table><tbody>");
    for (label, value) in rows {
        out.push_str(&format!("<tr><th>{}</th><td>{value}</td></tr>", esc(label)));
    }
    out.push_str("</tbody></table>");
    out
}

/// At most `max` characters, with an ellipsis when cut.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A number with at most `places` decimals, without trailing zeros.
pub fn num(value: f64, places: usize) -> String {
    let s = format!("{value:.places$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

/// A price with its currency: `$1,299.00`, `€19.99`, `129.00 CHF`.
pub fn money(amount: f64, currency: Option<&str>) -> String {
    let cents = (amount * 100.0).round() as i64;
    let whole = (cents / 100).abs();
    let frac = (cents % 100).abs();
    let mut digits = whole.to_string();
    let mut grouped = String::new();
    while digits.len() > 3 {
        let rest = digits.split_off(digits.len() - 3);
        grouped = format!(",{rest}{grouped}");
    }
    let number = format!(
        "{}{digits}{grouped}.{frac:02}",
        if cents < 0 { "-" } else { "" }
    );
    match currency.map(str::to_ascii_uppercase).as_deref() {
        None | Some("USD") => format!("${number}"),
        Some("EUR") => format!("€{number}"),
        Some("GBP") => format!("£{number}"),
        Some("JPY") => format!("¥{}", number.trim_end_matches(".00")),
        Some("CAD") => format!("CA${number}"),
        Some("AUD") => format!("A${number}"),
        Some("INR") => format!("₹{number}"),
        Some(other) => format!("{number} {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_links_and_money() {
        assert_eq!(esc("<a>&'\""), "&lt;a&gt;&amp;&#39;&quot;");
        assert_eq!(link("javascript:alert(1)", "x"), "x");
        assert_eq!(money(1299.0, Some("USD")), "$1,299.00");
        assert_eq!(money(19.5, Some("EUR")), "€19.50");
        assert_eq!(money(5.0, Some("CHF")), "5.00 CHF");
        assert_eq!(money(1_234_567.891, None), "$1,234,567.89");
        assert_eq!(num(4.50, 1), "4.5");
        assert_eq!(truncate("abcdef", 4), "abc…");
    }

    #[test]
    fn markdown_is_sanitised() {
        let html =
            markdown("# Hi\n\n<script>alert(1)</script>\n\n[x](javascript:alert(1)) **bold**");
        assert!(html.contains("<h1>Hi</h1>"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("javascript:"));
        assert!(html.contains("<strong>bold</strong>"));
    }
}
