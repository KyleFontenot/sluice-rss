//! Authentication shared by all API families, and login rate limiting.
//!
//! Accepted credentials:
//! - `Authorization: Bearer <token>` (native),
//! - `X-Auth-Token: <token>` (Miniflux),
//! - `Authorization: GoogleLogin auth=<token>` (Google Reader),
//! - `Authorization: Basic <user:password>` (Miniflux clients that log in with a password).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use axum::http::request::Parts;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sluice_core::auth as core_auth;
use sluice_store::User;

use crate::AppState;
use crate::error::ApiError;

/// Failed logins allowed per key (username or client address) per window.
const MAX_FAILURES: u32 = 10;
const WINDOW: Duration = Duration::from_secs(15 * 60);
/// How long a verified Basic-auth credential skips the slow password check.
const BASIC_CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// Hash compared against when the username doesn't exist, so a wrong
/// username takes as long as a wrong password.
static DUMMY_HASH: LazyLock<String> =
    LazyLock::new(|| core_auth::hash_password("sluice-dummy-password").unwrap_or_default());

#[derive(Default)]
pub struct LoginLimiter {
    failures: Mutex<HashMap<String, (u32, Instant)>>,
    basic_cache: Mutex<HashMap<String, (i64, Instant)>>,
    /// Inbound emails accepted per user in the current window.
    inbound: Mutex<HashMap<i64, (u32, Instant)>>,
}

impl LoginLimiter {
    pub(crate) fn blocked(&self, keys: &[String]) -> bool {
        let map = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        keys.iter().any(|k| {
            map.get(k)
                .is_some_and(|(n, since)| *n >= MAX_FAILURES && since.elapsed() < WINDOW)
        })
    }

    pub(crate) fn record_failure(&self, keys: &[String]) {
        let mut map = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > 10_000 {
            map.retain(|_, (_, since)| since.elapsed() < WINDOW);
        }
        for k in keys {
            let entry = map.entry(k.clone()).or_insert((0, Instant::now()));
            if entry.1.elapsed() >= WINDOW {
                *entry = (0, Instant::now());
            }
            entry.0 += 1;
        }
    }

    /// Counts one inbound email for `user_id`; false when the user is over
    /// `max` emails per `window`.
    pub(crate) fn allow_inbound(&self, user_id: i64, max: u32, window: Duration) -> bool {
        let mut map = self.inbound.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(user_id).or_insert((0, Instant::now()));
        if entry.1.elapsed() >= window {
            *entry = (0, Instant::now());
        }
        if entry.0 >= max {
            return false;
        }
        entry.0 += 1;
        true
    }

    fn record_success(&self, username_key: &str) {
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(username_key);
    }
}

/// The client's address: the proxy-provided one when configured to trust
/// it (Cloudflare Tunnel), else the TCP peer.
pub fn client_ip(parts: &Parts, trust_proxy: bool) -> String {
    if trust_proxy {
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        if let Some(ip) = header("cf-connecting-ip").or_else(|| header("x-forwarded-for")) {
            return ip;
        }
    }
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

/// Checks a username and password, with rate limiting. Used by the login
/// endpoints and Basic auth.
pub async fn login(
    state: &AppState,
    username: &str,
    password: &str,
    client: &str,
) -> Result<User, ApiError> {
    let username = username.trim();
    let keys = [
        format!("user:{}", username.to_lowercase()),
        format!("ip:{client}"),
    ];
    if state.limiter.blocked(&keys) {
        tracing::warn!(username, client, "login blocked by rate limit");
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed logins; try again later",
        ));
    }

    let user = state.store.user_by_username(username).await?;
    let stored = user
        .as_ref()
        .map_or_else(|| DUMMY_HASH.clone(), |u| u.password_hash.clone());
    let password = password.to_owned();
    let ok = tokio::task::spawn_blocking(move || core_auth::verify_password(&password, &stored))
        .await
        .map_err(ApiError::internal)?;

    match user {
        Some(user) if ok => {
            state.limiter.record_success(&keys[0]);
            Ok(user)
        }
        _ => {
            state.limiter.record_failure(&keys);
            tracing::warn!(username, client, "failed login");
            Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "wrong username or password",
            ))
        }
    }
}

/// Mints a token for `user` and returns its plaintext.
pub async fn issue_token(
    state: &AppState,
    user_id: i64,
    name: &str,
) -> Result<(i64, String), ApiError> {
    let token = core_auth::new_token().map_err(ApiError::internal)?;
    let id = state.store.create_token(user_id, name, &token.hash).await?;
    Ok((id, token.plaintext))
}

pub struct Authed {
    pub user: User,
    /// The token used, if any (None for Basic auth).
    pub token_id: Option<i64>,
}

/// Authenticates a request from any of the accepted credential headers.
pub async fn authenticate(parts: &Parts, state: &AppState) -> Result<Authed, ApiError> {
    let header = |name| {
        parts
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
    };

    let token = header("x-auth-token").map(str::to_owned).or_else(|| {
        let auth = header("authorization")?;
        if let Some(t) = auth.strip_prefix("Bearer ") {
            Some(t.trim().to_owned())
        } else {
            auth.strip_prefix("GoogleLogin auth=")
                .map(|t| t.trim().to_owned())
        }
    });
    if let Some(token) = token {
        return match state
            .store
            .authenticate_token(&core_auth::hash_token(&token))
            .await?
        {
            Some((user, token_id)) => Ok(Authed {
                user,
                token_id: Some(token_id),
            }),
            None => Err(ApiError::unauthorized()),
        };
    }

    if let Some(encoded) = header("authorization").and_then(|a| a.strip_prefix("Basic ")) {
        let decoded = STANDARD
            .decode(encoded.trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(ApiError::unauthorized)?;
        let (username, password) = decoded.split_once(':').ok_or_else(ApiError::unauthorized)?;

        let cache_key = core_auth::sha256_hex(&decoded);
        let cached = state
            .limiter
            .basic_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&cache_key)
            .filter(|(_, at)| at.elapsed() < BASIC_CACHE_TTL)
            .map(|(id, _)| *id);
        if let Some(user_id) = cached
            && let Ok(user) = state.store.user(user_id).await
        {
            return Ok(Authed {
                user,
                token_id: None,
            });
        }

        let user = login(
            state,
            username,
            password,
            &client_ip(parts, state.trust_proxy),
        )
        .await?;
        state
            .limiter
            .basic_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(cache_key, (user.id, Instant::now()));
        return Ok(Authed {
            user,
            token_id: None,
        });
    }

    Err(ApiError::unauthorized())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_blocks_after_max_failures() {
        let limiter = LoginLimiter::default();
        let keys = ["user:kyle".to_owned(), "ip:1.2.3.4".to_owned()];
        for _ in 0..MAX_FAILURES {
            assert!(!limiter.blocked(&keys));
            limiter.record_failure(&keys);
        }
        assert!(limiter.blocked(&keys));
        // The address stays blocked for other usernames too.
        assert!(limiter.blocked(&["user:other".to_owned(), "ip:1.2.3.4".to_owned()]));
        assert!(!limiter.blocked(&["user:other".to_owned(), "ip:5.6.7.8".to_owned()]));
    }
}
