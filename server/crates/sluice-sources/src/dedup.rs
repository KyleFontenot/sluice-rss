//! Keys for spotting the same story twice: a canonical URL and a title
//! fingerprint.

use sha2::{Digest, Sha256};
use url::Url;

/// Query parameters that only track where a click came from.
const TRACKING_PARAMS: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "yclid",
    "twclid",
    "igshid",
    "mc_cid",
    "mc_eid",
    "_hsenc",
    "_hsmi",
    "mkt_tok",
    "ref_src",
    "ref_url",
    "cmpid",
    "s_cid",
    "guccounter",
    "guce_referrer",
    "guce_referrer_sig",
    "smid",
    "smtyp",
    "ito",
    "ncid",
    "sr_share",
    "__twitter_impression",
];
const TRACKING_PREFIXES: &[&str] = &["utm_", "at_", "oly_", "vero_", "pk_", "mtm_", "hsa_"];

/// The URL with tracking parameters, fragment, `www.` and trailing slash
/// removed, and the scheme unified. `None` for URLs that can't identify an
/// article, such as a site's home page.
pub fn canonical_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            !TRACKING_PARAMS.contains(&k.as_str())
                && !TRACKING_PREFIXES.iter().any(|p| k.starts_with(p))
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        let mut sorted = kept;
        sorted.sort();
        url.query_pairs_mut().clear().extend_pairs(sorted);
    }
    let path = url.path().trim_end_matches('/').to_owned();
    if path.is_empty() && url.query().is_none() {
        return None;
    }
    let host = url.host_str()?.trim_start_matches("www.").to_owned();
    let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("https://{host}{port}{path}{query}"))
}

/// A fingerprint of the title, ignoring case and punctuation. `None` for
/// short titles ("Weekly thread"), which repeat without being the same story.
pub fn fingerprint(title: &str) -> Option<String> {
    let normalized: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let joined = normalized.join(" ");
    if normalized.len() < 5 || joined.len() < 25 {
        return None;
    }
    let digest = Sha256::digest(joined.as_bytes());
    Some(hex::encode(&digest[..12]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_urls() {
        assert_eq!(
            canonical_url("http://www.Example.com/post/1/?utm_source=rss&b=2&a=1#comments")
                .as_deref(),
            Some("https://example.com/post/1?a=1&b=2")
        );
        assert_eq!(
            canonical_url("https://example.com/a?fbclid=x&UTM_medium=y").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(canonical_url("https://example.com/"), None);
        assert_eq!(canonical_url("https://example.com/?utm_source=x"), None);
        assert_eq!(canonical_url("mailto:a@example.com"), None);
        assert_eq!(canonical_url(""), None);
    }

    #[test]
    fn fingerprints() {
        let a = fingerprint("Apple announces the new M7 MacBook Pro!");
        assert!(a.is_some());
        assert_eq!(a, fingerprint("apple announces the NEW m7 macbook pro"));
        assert_ne!(a, fingerprint("Apple announces the new M7 MacBook Air"));
        assert_eq!(fingerprint("Weekly thread"), None);
    }
}
