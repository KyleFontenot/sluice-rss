//! Reading the few namespaced elements feed-rs doesn't keep (`apod:credit`,
//! `letterboxd:memberRating`, `News:Source`, `podcast:chapters`...) from a
//! feed's raw XML. Deliberately small: items are split on `<item`, and an
//! element's text is taken between its tags, CDATA unwrapped and entities
//! decoded. Good enough for flat, machine-written elements; anything nested
//! goes through feed-rs.

/// The raw XML of each `<item>` (RSS) or `<entry>` (Atom), in order.
pub(crate) fn items(xml: &str) -> Vec<&str> {
    let tag = if xml.contains("<item") {
        "<item"
    } else {
        "<entry"
    };
    let close = if tag == "<item" {
        "</item>"
    } else {
        "</entry>"
    };
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = find_open(rest, tag) {
        let from = &rest[start..];
        let end = from.find(close).map_or(from.len(), |e| e + close.len());
        out.push(&from[..end]);
        rest = &from[end..];
    }
    out
}

/// The position of `<tag` followed by `>`, whitespace or `/` (so `<item`
/// doesn't match `<itemref`).
fn find_open(haystack: &str, tag: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = haystack[from..].find(tag) {
        let at = from + i;
        let next = haystack[at + tag.len()..].chars().next();
        if matches!(next, Some('>' | ' ' | '\t' | '\n' | '\r' | '/')) {
            return Some(at);
        }
        from = at + tag.len();
    }
    None
}

/// The text of the first `<name>…</name>` in `xml` (CDATA unwrapped,
/// entities decoded, trimmed); `None` when missing or empty.
pub(crate) fn text(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}");
    let start = find_open(xml, &open)?;
    let after = &xml[start + open.len()..];
    let gt = after.find('>')?;
    if after[..gt].ends_with('/') {
        return None;
    }
    let body = &after[gt + 1..];
    let close = format!("</{name}>");
    let end = body.find(&close)?;
    let raw = body[..end].trim();
    let value = match raw
        .strip_prefix("<![CDATA[")
        .and_then(|r| r.strip_suffix("]]>"))
    {
        Some(cdata) => cdata.to_owned(),
        None => decode(raw),
    };
    let value = value.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

/// The value of `attr` on the first `<name …>` element in `xml`.
pub(crate) fn attr(xml: &str, name: &str, attr: &str) -> Option<String> {
    let open = format!("<{name}");
    let start = find_open(xml, &open)?;
    let after = &xml[start + open.len()..];
    let tag = &after[..after.find('>')?];
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        let mut from = 0;
        while let Some(i) = tag[from..].find(&key) {
            let at = from + i;
            // A whole attribute name, not the end of a longer one.
            if at == 0 || tag[..at].ends_with(char::is_whitespace) {
                let value = &tag[at + key.len()..];
                let end = value.find(quote)?;
                return Some(decode(&value[..end])).filter(|v| !v.is_empty());
            }
            from = at + key.len();
        }
    }
    None
}

/// Decodes the XML entities and numeric character references in `s`.
pub(crate) fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(semi) = tail[..tail.len().min(12)].find(';') else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_elements_and_attributes() {
        let xml = r#"<rss><channel><item><title>A &amp; B</title><x:y><![CDATA[<b>hi</b>]]></x:y>
            <podcast:chapters url="https://e.x/c.json?a=1&amp;b=2" type="application/json"/></item>
            <itemref/><item><title>Two</title></item></channel></rss>"#;
        let items = items(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(text(items[0], "title").as_deref(), Some("A & B"));
        assert_eq!(text(items[0], "x:y").as_deref(), Some("<b>hi</b>"));
        assert_eq!(
            attr(items[0], "podcast:chapters", "url").as_deref(),
            Some("https://e.x/c.json?a=1&b=2")
        );
        assert_eq!(attr(items[0], "podcast:chapters", "rl"), None);
        assert_eq!(text(items[1], "title").as_deref(), Some("Two"));
        assert_eq!(decode("&#39;&#x41;&bogus;"), "'A&bogus;");
    }
}
