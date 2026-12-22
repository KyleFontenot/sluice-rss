//! Query-string and form parsing that keeps repeated keys, which both
//! Miniflux (`status=unread&status=read`) and Google Reader (`i=1&i=2`) use.

use url::form_urlencoded;

#[derive(Debug, Default, Clone)]
pub struct Params(Vec<(String, String)>);

impl Params {
    pub fn parse(text: &str) -> Self {
        Self(
            form_urlencoded::parse(text.as_bytes())
                .into_owned()
                .collect(),
        )
    }

    pub fn from_query(query: Option<&str>) -> Self {
        Self::parse(query.unwrap_or_default())
    }

    /// Appends the pairs of another set (e.g. a form body after the query).
    pub fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }

    pub fn all(&self, key: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
            .collect()
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|v| v.trim().parse().ok())
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.get(key)?.trim() {
            "1" | "true" | "yes" => Some(true),
            "0" | "false" | "no" => Some(false),
            _ => None,
        }
    }
}

/// Unix seconds to the stored timestamp format.
pub fn unix_to_stored(secs: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(secs, 0).map(sluice_core::time::format)
}

/// Stored timestamp to Unix microseconds (0 if unparseable).
pub fn stored_to_micros(ts: &str) -> i64 {
    sluice_core::time::parse(ts).map_or(0, |t| t.timestamp_micros())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_keys_and_types() {
        let p = Params::parse("status=unread&status=read&limit=20&starred=true&empty=");
        assert_eq!(p.all("status"), vec!["unread", "read"]);
        assert_eq!(p.int("limit"), Some(20));
        assert_eq!(p.bool("starred"), Some(true));
        assert_eq!(p.get("empty"), None);
        assert_eq!(
            unix_to_stored(0).as_deref(),
            Some("1970-01-01T00:00:00.000Z")
        );
        assert_eq!(stored_to_micros("1970-01-01T00:00:01.000Z"), 1_000_000);
    }
}
