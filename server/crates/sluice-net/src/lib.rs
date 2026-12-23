//! Guarded outbound HTTP for Sluice.
//!
//! Any account holder can point Sluice at a URL (a feed, a page to watch, a
//! calendar...), and the server then fetches it from inside its own network.
//! Without a guard that lets anyone reach `127.0.0.1`, the router, other
//! containers or a cloud metadata service (server-side request forgery).
//!
//! [`client_builder`] returns a `reqwest` builder that refuses those
//! addresses at connection time, in three places:
//!
//! - a DNS resolver that drops private answers, so a hostname that resolves
//!   (or re-resolves, as in DNS rebinding) to a private address is never
//!   connected to: the address checked is the address dialled;
//! - a connector layer that refuses literal-IP targets before dialling, and
//!   checks the peer address of every new connection after dialling as a
//!   backstop;
//! - a redirect policy that checks the scheme and host of every hop.
//!
//! Proxies from the environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`)
//! are ignored by guarded clients: through a proxy, the resolver and peer
//! checks would only ever see the proxy, so honouring one would silently
//! turn the guard off.
//!
//! What counts as private is [`is_private`]; [`FetchPolicy`] adds the
//! `SLUICE_ALLOW_PRIVATE_FETCH` switch and the `SLUICE_FETCH_ALLOWLIST`
//! exceptions.

use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use hyper_util::client::legacy::connect::{Connection, HttpInfo};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::Url;

/// What a refused fetch says. Names no address, so it tells a caller
/// nothing about what is or isn't listening inside the network.
pub const BLOCKED_MESSAGE: &str =
    "This address points inside the server's private network, which Sluice doesn't fetch";

type BoxError = Box<dyn StdError + Send + Sync>;

/// Why a guarded client refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The address is (or resolves to) a private, loopback, link-local or
    /// otherwise non-public address.
    #[error("{BLOCKED_MESSAGE}")]
    PrivateNetwork,
    /// Not an http or https URL.
    #[error("only http and https addresses can be fetched")]
    Scheme,
}

/// The [`Refused`] somewhere in `err`'s source chain, if any.
pub fn refused(err: &(dyn StdError + 'static)) -> Option<Refused> {
    let mut current = Some(err);
    while let Some(e) = current {
        if let Some(r) = e.downcast_ref::<Refused>() {
            return Some(*r);
        }
        current = e.source();
    }
    None
}

/// True when `err` (a `reqwest::Error`, usually) is a guard refusal.
pub fn is_refused(err: &(dyn StdError + 'static)) -> bool {
    refused(err).is_some()
}

#[derive(Debug, thiserror::Error)]
#[error("too many redirects")]
struct TooManyRedirects;

// ---------------------------------------------------------------------------
// Classifier

/// True for addresses Sluice must not fetch from unless allowed: loopback,
/// private (RFC 1918), shared/CGNAT, link-local (including the
/// `169.254.169.254` metadata service), unspecified, multicast, broadcast and
/// reserved, documentation and benchmarking ranges; for IPv6 also unique
/// local (`fc00::/7`), link- and site-local, and any IPv4-mapped,
/// IPv4-compatible, NAT64 (`64:ff9b::/96`) or 6to4 address whose embedded
/// IPv4 address is one of those.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0 // "this network", including 0.0.0.0
        || a == 10 // RFC 1918
        || (a == 100 && (64..=127).contains(&b)) // shared address space (CGNAT)
        || a == 127 // loopback
        || (a == 169 && b == 254) // link-local, cloud metadata
        || (a == 172 && (16..=31).contains(&b)) // RFC 1918
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // TEST-NET-1
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
        || (a == 192 && b == 168) // RFC 1918
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || (a == 198 && b == 51 && c == 100) // TEST-NET-2
        || (a == 203 && b == 0 && c == 113) // TEST-NET-3
        || a >= 224 // multicast, reserved, broadcast
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let embedded =
        |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    if ip.is_unspecified() || ip.is_loopback() {
        return true;
    }
    // ::ffff:a.b.c.d (mapped) and ::a.b.c.d (compatible, deprecated).
    if s[..5] == [0; 5] && (s[5] == 0xffff || s[5] == 0) {
        return is_private_v4(embedded(s[6], s[7]));
    }
    // NAT64 well-known prefix 64:ff9b::/96.
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_private_v4(embedded(s[6], s[7]));
    }
    // Local-use NAT64 64:ff9b:1::/48: translates into a local network.
    if s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1 {
        return true;
    }
    // 6to4 2002::/16 carries an IPv4 address in bits 16..48.
    if s[0] == 0x2002 {
        return is_private_v4(embedded(s[1], s[2]));
    }
    (s[0] == 0x100 && s[1..4] == [0, 0, 0]) // discard-only 100::/64
        || (s[0] == 0x2001 && s[1] < 0x200) // IETF protocol assignments 2001::/23 (Teredo, benchmarking)
        || (s[0] == 0x2001 && s[1] == 0xdb8) // documentation
        || (s[0] == 0x3fff && s[1] < 0x1000) // documentation 3fff::/20
        || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfec0 // site-local fec0::/10 (deprecated)
        || (s[0] & 0xff00) == 0xff00 // multicast
}

// ---------------------------------------------------------------------------
// Policy

/// An `SLUICE_FETCH_ALLOWLIST` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Allow {
    /// An exact host name, lower case, no trailing dot.
    Host(String),
    /// A domain and all its subdomains (`*.lan` or `.lan`).
    Domain(String),
    /// An address range.
    Net { addr: IpAddr, prefix: u8 },
}

impl Allow {
    fn parse(entry: &str) -> Result<Self, PolicyError> {
        let bad = || PolicyError::InvalidEntry(entry.to_owned());
        let raw = entry.trim();
        let unbracketed = raw
            .strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .unwrap_or(raw);
        if let Ok(ip) = unbracketed.parse::<IpAddr>() {
            let ip = ip.to_canonical();
            let prefix = if ip.is_ipv4() { 32 } else { 128 };
            return Ok(Self::Net { addr: ip, prefix });
        }
        if let Some((addr, prefix)) = raw.split_once('/') {
            let addr = addr.parse::<IpAddr>().map_err(|_| bad())?.to_canonical();
            let prefix: u8 = prefix.parse().map_err(|_| bad())?;
            let max = if addr.is_ipv4() { 32 } else { 128 };
            if prefix > max {
                return Err(bad());
            }
            return Ok(Self::Net { addr, prefix });
        }
        let host = raw.trim_end_matches('.').to_ascii_lowercase();
        let (domain, name) = match host.strip_prefix("*.").or_else(|| host.strip_prefix('.')) {
            Some(rest) => (true, rest.to_owned()),
            None => (false, host),
        };
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
            && !name.starts_with('.')
            && !name.contains("..");
        if !valid {
            return Err(bad());
        }
        Ok(if domain {
            Self::Domain(name)
        } else {
            Self::Host(name)
        })
    }

    fn contains_ip(&self, ip: IpAddr) -> bool {
        let Self::Net { addr, prefix } = self else {
            return false;
        };
        match (addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(*prefix)).unwrap_or(0);
                u32::from(*net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(*prefix)).unwrap_or(0);
                u128::from(*net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }

    fn matches_host(&self, host: &str) -> bool {
        match self {
            Self::Host(h) => h == host,
            Self::Domain(d) => {
                host == d
                    || host
                        .strip_suffix(d.as_str())
                        .is_some_and(|rest| rest.ends_with('.'))
            }
            Self::Net { .. } => false,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PolicyError {
    #[error("SLUICE_ALLOW_PRIVATE_FETCH must be true or false: {0:?}")]
    InvalidBool(String),
    #[error("SLUICE_FETCH_ALLOWLIST entry is not a host name, address or CIDR range: {0:?}")]
    InvalidEntry(String),
}

/// Which non-public addresses guarded clients may reach.
///
/// The default refuses every address [`is_private`] flags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchPolicy {
    allow_private: bool,
    allowlist: Vec<Allow>,
}

impl FetchPolicy {
    /// Refuses every private address (the default).
    pub fn strict() -> Self {
        Self::default()
    }

    /// Allows everything: the guard is off. For trusted single-user setups
    /// (`SLUICE_ALLOW_PRIVATE_FETCH=true`) and for tests against local
    /// servers.
    pub fn unrestricted() -> Self {
        Self {
            allow_private: true,
            allowlist: Vec::new(),
        }
    }

    /// Adds comma- or space-separated exceptions: host names (`nas.lan`),
    /// whole domains (`*.lan` or `.lan`), addresses (`192.168.1.20`,
    /// `[fd00::5]`) and CIDR ranges (`10.0.0.0/8`).
    pub fn with_allowlist(mut self, list: &str) -> Result<Self, PolicyError> {
        for entry in list
            .split([',', ' ', '\n', '\t'])
            .filter(|e| !e.trim().is_empty())
        {
            self.allowlist.push(Allow::parse(entry)?);
        }
        Ok(self)
    }

    /// Reads `SLUICE_ALLOW_PRIVATE_FETCH` and `SLUICE_FETCH_ALLOWLIST`.
    pub fn from_env() -> Result<Self, PolicyError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// [`from_env`](Self::from_env) through `lookup`, for tests.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, PolicyError> {
        let allow_private = match lookup("SLUICE_ALLOW_PRIVATE_FETCH")
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty())
        {
            None => false,
            Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
            Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
            Some(v) => return Err(PolicyError::InvalidBool(v)),
        };
        let policy = Self {
            allow_private,
            allowlist: Vec::new(),
        };
        match lookup("SLUICE_FETCH_ALLOWLIST") {
            Some(list) => policy.with_allowlist(&list),
            None => Ok(policy),
        }
    }

    /// True when the guard is off (`SLUICE_ALLOW_PRIVATE_FETCH`).
    pub fn allows_private_network(&self) -> bool {
        self.allow_private
    }

    /// True when the allowlist has entries.
    pub fn has_allowlist(&self) -> bool {
        !self.allowlist.is_empty()
    }

    /// Whether a connection to `ip` is allowed.
    pub fn allows_ip(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.allow_private || !is_private(ip) || self.allowlist.iter().any(|a| a.contains_ip(ip))
    }

    /// Whether `host` (a name, not an address) is allowlisted, so whatever
    /// it resolves to may be reached.
    pub fn allows_host(&self, host: &str) -> bool {
        if self.allow_private {
            return true;
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.allowlist.iter().any(|a| a.matches_host(&host))
    }

    /// Checks what can be checked without DNS: the scheme, and the host when
    /// it is a literal address. Names are checked when they're resolved.
    pub fn check_url(&self, url: &Url) -> Result<(), Refused> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Refused::Scheme);
        }
        match url.host() {
            Some(url::Host::Ipv4(ip)) if !self.allows_ip(IpAddr::V4(ip)) => {
                Err(Refused::PrivateNetwork)
            }
            Some(url::Host::Ipv6(ip)) if !self.allows_ip(IpAddr::V6(ip)) => {
                Err(Refused::PrivateNetwork)
            }
            Some(_) => Ok(()),
            None => Err(Refused::Scheme),
        }
    }

    /// Of the addresses `host` resolved to, the ones that may be dialled.
    /// Refuses when none may.
    pub fn filter_resolved(
        &self,
        host: &str,
        addrs: impl IntoIterator<Item = SocketAddr>,
    ) -> Result<Vec<SocketAddr>, Refused> {
        let trusted = self.allows_host(host);
        let kept: Vec<SocketAddr> = addrs
            .into_iter()
            .filter(|a| trusted || self.allows_ip(a.ip()))
            .collect();
        if kept.is_empty() {
            Err(Refused::PrivateNetwork)
        } else {
            Ok(kept)
        }
    }

    /// Whether a connection made for `host` (a name or an address, as in the
    /// URL) that ended up at `peer` is allowed.
    fn allows_connection(&self, host: Option<&str>, peer: Option<IpAddr>) -> bool {
        if self.allow_private {
            return true;
        }
        let named = host.filter(|h| h.parse::<IpAddr>().is_err());
        if named.is_some_and(|h| self.allows_host(h)) {
            return true;
        }
        // Without a peer address nothing can be verified: refuse.
        peer.is_some_and(|ip| self.allows_ip(ip))
    }
}

// ---------------------------------------------------------------------------
// reqwest wiring

/// A `reqwest` client builder with the guard installed for `policy`:
/// resolver, connector check, redirect policy (at most `max_redirects`
/// hops, each checked) and no proxies. Add a user agent and timeouts, then
/// build.
pub fn client_builder(policy: &FetchPolicy, max_redirects: usize) -> reqwest::ClientBuilder {
    let policy = Arc::new(policy.clone());
    let redirects = Arc::clone(&policy);
    reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(GuardedResolver {
            policy: Arc::clone(&policy),
        })
        .connector_layer(GuardLayer { policy })
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > max_redirects {
                return attempt.error(TooManyRedirects);
            }
            match redirects.check_url(attempt.url()) {
                Ok(()) => attempt.follow(),
                Err(refused) => attempt.error(refused),
            }
        }))
}

/// Resolves with the system resolver, then drops private answers.
#[derive(Clone)]
struct GuardedResolver {
    policy: Arc<FetchPolicy>,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let policy = Arc::clone(&self.policy);
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let kept = policy.filter_resolved(&host, found)?;
            Ok(Box::new(kept.into_iter()) as Addrs)
        })
    }
}

#[derive(Clone)]
struct GuardLayer {
    policy: Arc<FetchPolicy>,
}

impl<S> tower::Layer<S> for GuardLayer {
    type Service = GuardService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        GuardService {
            inner,
            policy: Arc::clone(&self.policy),
        }
    }
}

/// Wraps reqwest's connector. Before dialling it refuses literal private
/// addresses (names were already filtered by [`GuardedResolver`]); after
/// dialling it checks the peer address, so nothing reaches a private
/// address through a path the other checks missed.
#[derive(Clone)]
struct GuardService<S> {
    inner: S,
    policy: Arc<FetchPolicy>,
}

/// The target host of a connector request. reqwest hands layers an opaque
/// type whose only window is its `Debug` output, `Unnameable(<uri>)`. When
/// that can't be read the host is `None`, and the after-dial check (which
/// then can't honour host allowlist entries) decides alone.
fn target_host(request: &impl fmt::Debug) -> Option<String> {
    let text = format!("{request:?}");
    let inner = text.strip_prefix("Unnameable(")?.strip_suffix(')')?;
    let uri: http::Uri = inner.parse().ok()?;
    let host = uri.host()?;
    Some(
        host.strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host)
            .to_owned(),
    )
}

type ConnectFuture<T> = Pin<Box<dyn Future<Output = Result<T, BoxError>> + Send>>;

impl<S, R> tower::Service<R> for GuardService<S>
where
    S: tower::Service<R> + Clone + Send + 'static,
    S::Response: Connection + Send + 'static,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
    R: fmt::Debug,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = ConnectFuture<S::Response>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: R) -> Self::Future {
        let policy = Arc::clone(&self.policy);
        let host = target_host(&request);
        if let Some(ip) = host.as_deref().and_then(|h| h.parse::<IpAddr>().ok())
            && !policy.allows_ip(ip)
        {
            return Box::pin(std::future::ready(Err(
                Box::new(Refused::PrivateNetwork) as BoxError
            )));
        }
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let connecting = inner.call(request);
        Box::pin(async move {
            let conn = connecting.await.map_err(Into::into)?;
            let mut extensions = http::Extensions::new();
            conn.connected().get_extras(&mut extensions);
            let peer = extensions.get::<HttpInfo>().map(|i| i.remote_addr().ip());
            if policy.allows_connection(host.as_deref(), peer) {
                Ok(conn)
            } else {
                Err(Box::new(Refused::PrivateNetwork) as BoxError)
            }
        })
    }
}

#[cfg(test)]
mod tests;
