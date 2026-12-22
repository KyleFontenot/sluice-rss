//! Runtime configuration, read from `SLUICE_*` environment variables.

use std::net::SocketAddr;
use std::path::PathBuf;

/// Default listen address. Inside the container Sluice binds all interfaces;
/// the Quadlet unit publishes the port on 127.0.0.1 only.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8080";
pub const DEFAULT_DATA_DIR: &str = "/data";

#[derive(Debug, Clone)]
pub struct Config {
    /// Address the HTTP server binds to (`SLUICE_LISTEN`).
    pub listen: SocketAddr,
    /// Directory holding the SQLite database and other state (`SLUICE_DATA_DIR`).
    pub data_dir: PathBuf,
    /// Public base URL, e.g. `https://sluice.kylefontenot.com` (`SLUICE_BASE_URL`).
    /// Used when the server has to print links to itself.
    pub base_url: Option<String>,
    /// Default minutes between checks of a healthy feed (`SLUICE_POLL_INTERVAL_MINUTES`).
    pub poll_interval_minutes: u32,
    /// Feeds fetched at the same time (`SLUICE_FETCH_CONCURRENCY`).
    pub fetch_concurrency: usize,
    /// Created on startup when the database has no users yet
    /// (`SLUICE_ADMIN_USERNAME` and `SLUICE_ADMIN_PASSWORD`).
    pub bootstrap_admin: Option<(String, String)>,
    /// Trust `CF-Connecting-IP` / `X-Forwarded-For` for the client address, as
    /// when running behind Cloudflare Tunnel (`SLUICE_TRUST_PROXY`).
    pub trust_proxy: bool,
    /// Server-wide AI endpoint, used by users who haven't set their own.
    pub ai: AiDefaults,
    /// Folder holding a built single-page web app to serve at `/`
    /// (`SLUICE_WEB_DIR`), e.g. a reader app's static build. Optional.
    pub web_dir: Option<PathBuf>,
}

/// Defaults for the bring-your-own-LLM features (`SLUICE_AI_BASE_URL`,
/// `SLUICE_AI_API_KEY`, `SLUICE_AI_MODEL`). Any OpenAI-compatible endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiDefaults {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{var} is not a valid socket address: {value:?}")]
    InvalidListen { var: &'static str, value: String },
    #[error("{var} must start with http:// or https://: {value:?}")]
    InvalidBaseUrl { var: &'static str, value: String },
    #[error("{var} must be a positive whole number: {value:?}")]
    InvalidNumber { var: &'static str, value: String },
    #[error("{var} must be true or false: {value:?}")]
    InvalidBool { var: &'static str, value: String },
    #[error("SLUICE_ADMIN_USERNAME and SLUICE_ADMIN_PASSWORD must be set together")]
    PartialAdmin,
}

impl Config {
    /// Reads configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads configuration through `lookup`, which makes it testable without
    /// touching the real environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |key: &str| {
            lookup(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };

        let listen_raw = get("SLUICE_LISTEN").unwrap_or_else(|| DEFAULT_LISTEN.to_owned());
        let listen = listen_raw.parse().map_err(|_| ConfigError::InvalidListen {
            var: "SLUICE_LISTEN",
            value: listen_raw.clone(),
        })?;

        let data_dir =
            PathBuf::from(get("SLUICE_DATA_DIR").unwrap_or_else(|| DEFAULT_DATA_DIR.to_owned()));

        let base_url = match get("SLUICE_BASE_URL") {
            Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                Some(url.trim_end_matches('/').to_owned())
            }
            Some(url) => {
                return Err(ConfigError::InvalidBaseUrl {
                    var: "SLUICE_BASE_URL",
                    value: url,
                });
            }
            None => None,
        };

        let number = |var: &'static str, default: u64| -> Result<u64, ConfigError> {
            match get(var) {
                None => Ok(default),
                Some(v) => v
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or(ConfigError::InvalidNumber { var, value: v }),
            }
        };
        let poll_interval_minutes =
            u32::try_from(number("SLUICE_POLL_INTERVAL_MINUTES", 30)?).unwrap_or(u32::MAX);
        let fetch_concurrency =
            usize::try_from(number("SLUICE_FETCH_CONCURRENCY", 8)?).unwrap_or(8);

        let bootstrap_admin = match (
            get("SLUICE_ADMIN_USERNAME"),
            lookup("SLUICE_ADMIN_PASSWORD"),
        ) {
            (Some(u), Some(p)) if !p.is_empty() => Some((u, p)),
            (None, None) => None,
            (None, Some(p)) if p.is_empty() => None,
            _ => return Err(ConfigError::PartialAdmin),
        };

        let trust_proxy = match get("SLUICE_TRUST_PROXY").map(|v| v.to_ascii_lowercase()) {
            None => false,
            Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
            Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
            Some(v) => {
                return Err(ConfigError::InvalidBool {
                    var: "SLUICE_TRUST_PROXY",
                    value: v,
                });
            }
        };

        let ai_base_url = match get("SLUICE_AI_BASE_URL") {
            Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                Some(url.trim_end_matches('/').to_owned())
            }
            Some(url) => {
                return Err(ConfigError::InvalidBaseUrl {
                    var: "SLUICE_AI_BASE_URL",
                    value: url,
                });
            }
            None => None,
        };
        let ai = AiDefaults {
            base_url: ai_base_url,
            api_key: get("SLUICE_AI_API_KEY"),
            model: get("SLUICE_AI_MODEL"),
        };

        let web_dir = get("SLUICE_WEB_DIR").map(PathBuf::from);

        Ok(Self {
            listen,
            data_dir,
            base_url,
            poll_interval_minutes,
            fetch_concurrency,
            bootstrap_admin,
            trust_proxy,
            ai,
            web_dir,
        })
    }

    /// Path of the SQLite database file.
    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("sluice.db")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    #[test]
    fn defaults() {
        let c = config(&[]).unwrap();
        assert_eq!(c.listen.to_string(), DEFAULT_LISTEN);
        assert_eq!(c.database_path(), PathBuf::from("/data/sluice.db"));
        assert!(c.base_url.is_none());
    }

    #[test]
    fn overrides_and_trailing_slash() {
        let c = config(&[
            ("SLUICE_LISTEN", "127.0.0.1:9000"),
            ("SLUICE_DATA_DIR", "/tmp/s"),
            ("SLUICE_BASE_URL", "https://sluice.example.com/"),
        ])
        .unwrap();
        assert_eq!(c.listen.port(), 9000);
        assert_eq!(c.database_path(), PathBuf::from("/tmp/s/sluice.db"));
        assert_eq!(c.base_url.as_deref(), Some("https://sluice.example.com"));
    }

    #[test]
    fn rejects_bad_values() {
        assert!(matches!(
            config(&[("SLUICE_LISTEN", "nope")]),
            Err(ConfigError::InvalidListen { .. })
        ));
        assert!(matches!(
            config(&[("SLUICE_BASE_URL", "sluice.example.com")]),
            Err(ConfigError::InvalidBaseUrl { .. })
        ));
    }

    #[test]
    fn numbers_bools_and_admin() {
        let c = config(&[
            ("SLUICE_POLL_INTERVAL_MINUTES", "15"),
            ("SLUICE_TRUST_PROXY", "true"),
            ("SLUICE_ADMIN_USERNAME", "kyle"),
            ("SLUICE_ADMIN_PASSWORD", "pw with spaces "),
        ])
        .unwrap();
        assert_eq!(c.poll_interval_minutes, 15);
        assert_eq!(c.ai, AiDefaults::default());
        let with_ai = config(&[
            (
                "SLUICE_AI_BASE_URL",
                "http://host.containers.internal:8012/v1/",
            ),
            ("SLUICE_AI_MODEL", "qwen3.6-fast"),
        ])
        .unwrap();
        assert_eq!(
            with_ai.ai.base_url.as_deref(),
            Some("http://host.containers.internal:8012/v1")
        );
        assert_eq!(with_ai.ai.model.as_deref(), Some("qwen3.6-fast"));
        assert!(c.trust_proxy);
        // Passwords are not trimmed.
        assert_eq!(
            c.bootstrap_admin,
            Some(("kyle".into(), "pw with spaces ".into()))
        );
        assert!(matches!(
            config(&[("SLUICE_POLL_INTERVAL_MINUTES", "0")]),
            Err(ConfigError::InvalidNumber { .. })
        ));
        assert!(matches!(
            config(&[("SLUICE_ADMIN_USERNAME", "kyle")]),
            Err(ConfigError::PartialAdmin)
        ));
    }

    #[test]
    fn blank_values_fall_back_to_defaults() {
        let c = config(&[("SLUICE_LISTEN", "  "), ("SLUICE_BASE_URL", "")]).unwrap();
        assert_eq!(c.listen.to_string(), DEFAULT_LISTEN);
        assert!(c.base_url.is_none());
    }
}
