//! Tolerant JSON reading for small models: code fences, chatter around the
//! JSON, trailing commas and single objects where a list was asked for.

use serde_json::Value;

/// Finds the first JSON object or array in `text` and parses it.
pub fn extract(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();
    let mut start = 0;
    while let Some(offset) = text[start..].find(['{', '[']) {
        let begin = start + offset;
        if let Some(end) = matching_end(bytes, begin) {
            let candidate = &text[begin..=end];
            if let Ok(v) = serde_json::from_str(candidate) {
                return Some(v);
            }
            if let Ok(v) = serde_json::from_str(&without_trailing_commas(candidate)) {
                return Some(v);
            }
        }
        start = begin + 1;
    }
    None
}

/// Index of the bracket closing the one at `begin`, skipping strings.
fn matching_end(bytes: &[u8], begin: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(begin) {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn without_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut in_string = false;
    let mut escaped = false;
    for (i, &c) in chars.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            out.push(c);
            continue;
        }
        if c == '"' {
            in_string = true;
        }
        if c == ',' {
            let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}' | ']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// A string field, trimmed; `None` when missing or empty.
pub fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A number field that may come as a number or a string ("0.9", "90%").
pub fn num_field(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let s = s.trim();
            match s.strip_suffix('%') {
                Some(p) => p.trim().parse::<f64>().ok().map(|p| p / 100.0),
                None => s.parse().ok(),
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_json_in_chatter() {
        let v = extract("Sure! ```json\n{\"verdict\": \"ad\", \"note\": \"a } b\"}\n```").unwrap();
        assert_eq!(v["verdict"], "ad");
        assert_eq!(v["note"], "a } b");
        let v = extract("[{\"id\": 1,}, {\"id\": 2},]").unwrap();
        assert_eq!(v.as_array().unwrap().len(), 2);
        assert!(extract("no json here {").is_none());
        // Skips a bracket that isn't JSON and finds the next one.
        let v = extract("[note] {\"a\": 1}").unwrap();
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn numbers_in_many_forms() {
        let v: Value = serde_json::json!({"a": 0.9, "b": "0.7", "c": "85%", "d": true});
        assert_eq!(num_field(&v, "a"), Some(0.9));
        assert_eq!(num_field(&v, "b"), Some(0.7));
        assert_eq!(num_field(&v, "c"), Some(0.85));
        assert_eq!(num_field(&v, "d"), None);
    }
}
