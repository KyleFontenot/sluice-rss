//! Small helpers for the cards' HTML fallback. Every value is escaped.

/// Escapes text for HTML content and attribute values.
pub(crate) fn esc(text: &str) -> String {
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
pub(crate) fn link(url: &str, text: &str) -> String {
    if url.starts_with("https://") || url.starts_with("http://") {
        format!("<a href=\"{}\">{}</a>", esc(url), esc(text))
    } else {
        esc(text)
    }
}

/// A table from a header row and body rows (cells are already escaped).
pub(crate) fn table(head: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::from("<table><thead><tr>");
    for h in head {
        out.push_str(&format!("<th>{}</th>", esc(h)));
    }
    out.push_str("</tr></thead><tbody>");
    for row in rows {
        out.push_str("<tr>");
        for cell in row {
            out.push_str(&format!("<td>{cell}</td>"));
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
    out
}

/// A number with at most `places` decimals, without trailing zeros.
pub(crate) fn num(value: f64, places: usize) -> String {
    let s = format!("{value:.places$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

/// "3:05 PM" from a local `YYYY-MM-DDTHH:MM` (or longer) string.
pub(crate) fn clock(local: &str) -> String {
    let Some(t) = local.get(11..16) else {
        return local.to_owned();
    };
    let (h, m) = t.split_once(':').unwrap_or((t, "00"));
    let h: u32 = h.parse().unwrap_or(0);
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{h12}:{m} {ampm}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_links() {
        assert_eq!(
            esc("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert_eq!(link("javascript:alert(1)", "x"), "x");
        assert!(link("https://a.example/?q=1&b=2", "y").contains("q=1&amp;b=2"));
        assert_eq!(num(1.50, 2), "1.5");
        assert_eq!(num(2.0, 1), "2");
        assert_eq!(clock("2026-12-22T18:30"), "6:30 PM");
        assert_eq!(clock("2026-12-22T00:05"), "12:05 AM");
    }
}
