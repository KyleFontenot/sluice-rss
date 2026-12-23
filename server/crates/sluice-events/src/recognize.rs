//! What the Add box could do with the user's input as an event channel
//! (no network): a crates.io, npm, PyPI, Docker Hub, GHCR, GitHub, GitLab or
//! Codeberg address offers "Track releases"; a product page offers price
//! tracking; any page can be watched; "earthquakes" and "webhook" name
//! their kinds.

use serde_json::json;

use crate::releases::normalize_name;
use crate::{ReleaseSource, Suggestion};

fn releases(source: ReleaseSource, name: &str, rank: u8) -> Option<Suggestion> {
    let name = normalize_name(source, name).ok()?;
    Some(Suggestion {
        event_type: "releases",
        label: format!("Track releases of {name} on {}", source.label()),
        description: if source.is_image() {
            "A post for each new image version tag, newest only.".into()
        } else if source.is_forge() {
            "A post for each new release with its notes; prereleases optional.".into()
        } else {
            "A post for each new version.".into()
        },
        config: json!({ "source": source, "name": name }),
        rank,
    })
}

/// Whether an address looks like a product page.
pub fn looks_like_product(u: &url::Url) -> bool {
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    let path = u.path().to_ascii_lowercase();
    crate::price::is_amazon(u.as_str()) && (path.contains("/dp/") || path.contains("/gp/product/"))
        || path.contains("/products/")
        || path.contains("/product/")
        || path.contains("/p/")
        || path.contains("/ip/")
        || path.contains("/item/")
        || path.contains("/itm/")
        || path.ends_with(".p")
        || u.query_pairs().any(|(k, _)| k == "skuId" || k == "sku")
        || host.starts_with("shop.")
        || host.starts_with("store.")
}

/// Suggestions, most likely first.
pub fn recognize(input: &str) -> Vec<Suggestion> {
    let raw = input.trim();
    let lower = raw.to_ascii_lowercase();
    let mut out = Vec::new();
    if raw.is_empty() || raw.len() > 2000 {
        return out;
    }
    match lower.as_str() {
        "earthquake" | "earthquakes" | "quake" | "quakes" | "usgs" | "seismic" => {
            out.push(Suggestion {
                event_type: "earthquakes",
                label: "Earthquakes from the USGS".into(),
                description: "Each quake above a magnitude, anywhere or near a place.".into(),
                config: json!({}),
                rank: 3,
            })
        }
        "webhook" | "webhooks" | "hook" => out.push(Suggestion {
            event_type: "webhook",
            label: "A webhook".into(),
            description: "A private address that turns POSTs into posts.".into(),
            config: json!({}),
            rank: 3,
        }),
        _ => {}
    }
    // Shorthands: crate:serde, npm:react, pypi:requests, docker:nginx, ghcr:owner/image.
    if let Some((scheme, name)) = raw.split_once(':') {
        let source = match scheme.to_ascii_lowercase().as_str() {
            "crate" | "crates" | "cargo" => Some(ReleaseSource::Crates),
            "npm" => Some(ReleaseSource::Npm),
            "pypi" | "pip" => Some(ReleaseSource::Pypi),
            "docker" | "dockerhub" => Some(ReleaseSource::Dockerhub),
            "ghcr" => Some(ReleaseSource::Ghcr),
            "github" | "gh" => Some(ReleaseSource::Github),
            "gitlab" => Some(ReleaseSource::Gitlab),
            "codeberg" => Some(ReleaseSource::Codeberg),
            _ => None,
        };
        if let Some(s) = source
            && !name.starts_with("//")
            && let Some(sug) = releases(s, name, 3)
        {
            out.push(sug);
            return out;
        }
    }
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        raw.to_owned()
    } else if raw.contains('.')
        && !raw.contains(' ')
        && !raw.starts_with('@')
        && !raw.starts_with('!')
    {
        format!("https://{raw}")
    } else {
        return out;
    };
    let Ok(u) = url::Url::parse(&with_scheme) else {
        return out;
    };
    let host = u
        .host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let segs: Vec<&str> = u
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let path = segs.join("/");
    let release = match (host.as_str(), segs.as_slice()) {
        ("crates.io", ["crates", name, ..])
        | ("lib.rs", ["crates", name, ..])
        | ("docs.rs", ["crate", name, ..]) => releases(ReleaseSource::Crates, name, 3),
        ("docs.rs", [name, ..]) => releases(ReleaseSource::Crates, name, 3),
        ("npmjs.com", ["package", ..]) => releases(ReleaseSource::Npm, &segs[1..].join("/"), 3),
        ("pypi.org", ["project", name, ..]) => releases(ReleaseSource::Pypi, name, 3),
        ("hub.docker.com", ["_", name, ..]) => releases(ReleaseSource::Dockerhub, name, 3),
        ("hub.docker.com", ["r", ns, name, ..]) => {
            releases(ReleaseSource::Dockerhub, &format!("{ns}/{name}"), 3)
        }
        ("ghcr.io", [_, _, ..]) => releases(ReleaseSource::Ghcr, &path, 3),
        ("github.com", [owner, _, "pkgs", "container", image, ..]) => {
            releases(ReleaseSource::Ghcr, &format!("{owner}/{image}"), 3)
        }
        ("github.com", [owner, repo, ..]) => {
            releases(ReleaseSource::Github, &format!("{owner}/{repo}"), 2)
        }
        ("gitlab.com", [_, _, ..]) => releases(ReleaseSource::Gitlab, &path, 2),
        ("codeberg.org", [owner, repo, ..]) => {
            releases(ReleaseSource::Codeberg, &format!("{owner}/{repo}"), 2)
        }
        _ => None,
    };
    if let Some(r) = release {
        out.push(r);
        return out;
    }
    if host == "earthquake.usgs.gov" {
        out.push(Suggestion {
            event_type: "earthquakes",
            label: "Earthquakes from the USGS".into(),
            description: "Each quake above a magnitude, anywhere or near a place.".into(),
            config: json!({}),
            rank: 3,
        });
        return out;
    }
    let url = u.to_string();
    if looks_like_product(&u) {
        out.push(Suggestion {
            event_type: "price",
            label: format!("Track the price at {host}"),
            description: "Posts when the price drops or it's back in stock, with a price history."
                .into(),
            config: json!({ "url": url }),
            rank: 2,
        });
    }
    out.push(Suggestion {
        event_type: "page_watch",
        label: format!("Watch this page on {host} for changes"),
        description: "Posts what text was added or removed, ignoring clocks and counters.".into(),
        config: json!({ "url": url }),
        rank: 1,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(input: &str) -> (String, serde_json::Value) {
        let s = recognize(input);
        let f = s.first().unwrap_or_else(|| panic!("nothing for {input}"));
        (f.event_type.to_owned(), f.config.clone())
    }

    #[test]
    fn registries() {
        assert_eq!(
            first("https://crates.io/crates/serde_json").1["name"],
            "serde_json"
        );
        assert_eq!(
            first("https://www.npmjs.com/package/@sveltejs/kit").1["name"],
            "@sveltejs/kit"
        );
        assert_eq!(first("pypi.org/project/requests/").1["source"], "pypi");
        assert_eq!(
            first("https://hub.docker.com/_/nginx").1["name"],
            "library/nginx"
        );
        assert_eq!(
            first("https://hub.docker.com/r/grafana/grafana").1["name"],
            "grafana/grafana"
        );
        assert_eq!(
            first("https://github.com/home-assistant/core/pkgs/container/home-assistant").1["source"],
            "ghcr"
        );
        assert_eq!(
            first("https://github.com/BurntSushi/ripgrep").1["source"],
            "github"
        );
        assert_eq!(first("crate:tokio").1["name"], "tokio");
        assert_eq!(first("docker:nginx").1["name"], "library/nginx");
    }

    #[test]
    fn pages_and_products() {
        let s = recognize("https://www.amazon.com/dp/B0D1XD1ZV3");
        assert_eq!(s[0].event_type, "price");
        assert_eq!(s[1].event_type, "page_watch");
        let s = recognize("https://example.com/status");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].event_type, "page_watch");
        assert_eq!(first("earthquakes").0, "earthquakes");
        assert_eq!(first("webhook").0, "webhook");
        assert!(recognize("!rust@programming.dev").is_empty());
        assert!(recognize("hn 100").is_empty());
    }
}
