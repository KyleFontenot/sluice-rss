use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;

fn private(s: &str) -> bool {
    is_private(s.parse().unwrap())
}

#[test]
fn classifies_ipv4() {
    for ip in [
        "0.0.0.0",
        "0.1.2.3",
        "10.0.0.1",
        "10.255.255.255",
        "100.64.0.1",
        "100.127.255.254",
        "127.0.0.1",
        "127.9.9.9",
        "169.254.169.254",
        "169.254.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.7",
        "203.0.113.9",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
    ] {
        assert!(private(ip), "{ip} should be private");
    }
    for ip in [
        "1.1.1.1",
        "8.8.8.8",
        "9.255.255.255",
        "11.0.0.1",
        "100.63.255.255",
        "100.128.0.1",
        "169.253.0.1",
        "172.15.255.255",
        "172.32.0.1",
        "192.0.1.1",
        "192.169.0.1",
        "198.17.0.1",
        "198.20.0.1",
        "203.0.114.1",
        "223.255.255.255",
    ] {
        assert!(!private(ip), "{ip} should be public");
    }
}

#[test]
fn classifies_ipv6() {
    for ip in [
        "::",
        "::1",
        "fc00::1",
        "fd12:3456:789a::1",
        "fe80::1",
        "febf::1",
        "fec0::1",
        "ff02::1",
        "ff0e::1",
        "2001:db8::1",
        "2001::1",
        "2001:2::1",
        "100::1",
        "3fff::1",
        "64:ff9b:1::1",
    ] {
        assert!(private(ip), "{ip} should be private");
    }
    for ip in [
        "2606:4700:4700::1111",
        "2a00:1450:4001:81c::200e",
        "2001:4860:4860::8888",
        "fb00::1",
        "fe00::1",
    ] {
        assert!(!private(ip), "{ip} should be public");
    }
}

#[test]
fn classifies_embedded_ipv4() {
    // IPv4-mapped.
    assert!(private("::ffff:127.0.0.1"));
    assert!(private("::ffff:10.1.2.3"));
    assert!(private("::ffff:169.254.169.254"));
    assert!(private("::ffff:7f00:1"));
    assert!(!private("::ffff:8.8.8.8"));
    // IPv4-compatible (deprecated).
    assert!(private("::127.0.0.1"));
    assert!(private("::192.168.0.1"));
    assert!(!private("::8.8.8.8"));
    // NAT64 well-known prefix.
    assert!(private("64:ff9b::127.0.0.1"));
    assert!(private("64:ff9b::a9fe:a9fe"));
    assert!(private("64:ff9b::192.168.1.1"));
    assert!(!private("64:ff9b::8.8.8.8"));
    // 6to4.
    assert!(private("2002:7f00:1::"));
    assert!(private("2002:c0a8:101::1"));
    assert!(!private("2002:808:808::1"));
}

#[test]
fn policy_from_env() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        FetchPolicy::from_lookup(move |k| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| (*v).to_owned())
        })
    };
    assert_eq!(env(&[]).unwrap(), FetchPolicy::strict());
    assert!(
        env(&[("SLUICE_ALLOW_PRIVATE_FETCH", "true")])
            .unwrap()
            .allows_private_network()
    );
    assert!(
        !env(&[("SLUICE_ALLOW_PRIVATE_FETCH", "off")])
            .unwrap()
            .allows_private_network()
    );
    assert_eq!(
        env(&[("SLUICE_ALLOW_PRIVATE_FETCH", "maybe")]),
        Err(PolicyError::InvalidBool("maybe".into()))
    );
    let p = env(&[(
        "SLUICE_FETCH_ALLOWLIST",
        "host.containers.internal, 192.168.1.0/24 [fd00::5] *.lan",
    )])
    .unwrap();
    assert!(p.allows_host("host.containers.internal"));
    assert!(p.allows_host("HOST.containers.internal."));
    assert!(!p.allows_host("containers.internal"));
    assert!(p.allows_host("nas.lan"));
    assert!(p.allows_host("a.b.lan"));
    assert!(p.allows_host("lan"));
    assert!(!p.allows_host("plan"));
    assert!(p.allows_ip("192.168.1.77".parse().unwrap()));
    assert!(p.allows_ip("::ffff:192.168.1.77".parse().unwrap()));
    assert!(!p.allows_ip("192.168.2.1".parse().unwrap()));
    assert!(p.allows_ip("fd00::5".parse().unwrap()));
    assert!(!p.allows_ip("fd00::6".parse().unwrap()));
    assert!(p.allows_ip("8.8.8.8".parse().unwrap()));
    for bad in ["10.0.0.0/33", "not a host!", "1.2.3.4/x", "a..b"] {
        assert!(
            FetchPolicy::strict().with_allowlist(bad).is_err(),
            "{bad} should not parse"
        );
    }
}

#[test]
fn checks_urls() {
    let strict = FetchPolicy::strict();
    let check = |p: &FetchPolicy, u: &str| p.check_url(&Url::parse(u).unwrap());
    assert_eq!(check(&strict, "https://example.com/feed"), Ok(()));
    assert_eq!(check(&strict, "http://8.8.8.8/"), Ok(()));
    for u in [
        "http://127.0.0.1:8080/",
        "http://[::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://169.254.169.254/latest/meta-data/",
        "http://2130706433/",
        "http://0x7f.1/",
        "http://10.0.0.1/",
        "http://[fd00::1]/",
        "http://[64:ff9b::7f00:1]/",
    ] {
        assert_eq!(check(&strict, u), Err(Refused::PrivateNetwork), "{u}");
    }
    assert_eq!(check(&strict, "file:///etc/passwd"), Err(Refused::Scheme));
    assert_eq!(
        check(&strict, "gopher://example.com/"),
        Err(Refused::Scheme)
    );
    let open = FetchPolicy::unrestricted();
    assert_eq!(check(&open, "http://127.0.0.1/"), Ok(()));
    let listed = FetchPolicy::strict().with_allowlist("127.0.0.1").unwrap();
    assert_eq!(check(&listed, "http://127.0.0.1:9/"), Ok(()));
    assert_eq!(
        check(&listed, "http://127.0.0.2/"),
        Err(Refused::PrivateNetwork)
    );
}

#[test]
fn filters_resolved_addresses() {
    let addr = |s: &str| SocketAddr::new(s.parse().unwrap(), 0);
    let strict = FetchPolicy::strict();
    // A name that resolves to loopback (or a rebinding answer) is refused.
    assert_eq!(
        strict.filter_resolved("evil.example", [addr("127.0.0.1")]),
        Err(Refused::PrivateNetwork)
    );
    assert_eq!(
        strict.filter_resolved("evil.example", [addr("169.254.169.254"), addr("::1")]),
        Err(Refused::PrivateNetwork)
    );
    // Mixed answers keep only the public ones: those are what's dialled.
    assert_eq!(
        strict.filter_resolved("mixed.example", [addr("10.0.0.1"), addr("93.184.215.14")]),
        Ok(vec![addr("93.184.215.14")])
    );
    // An allowlisted name may resolve anywhere.
    let listed = FetchPolicy::strict()
        .with_allowlist("host.containers.internal")
        .unwrap();
    assert_eq!(
        listed.filter_resolved("host.containers.internal", [addr("10.88.0.1")]),
        Ok(vec![addr("10.88.0.1")])
    );
    assert!(
        listed
            .filter_resolved("other.internal", [addr("10.88.0.1")])
            .is_err()
    );
}

#[test]
fn reads_connector_target() {
    #[derive(Debug)]
    #[allow(dead_code)]
    struct Unnameable(http::Uri);
    let host = |u: &str| target_host(&Unnameable(u.parse().unwrap()));
    assert_eq!(host("http://127.0.0.1:8080/").as_deref(), Some("127.0.0.1"));
    assert_eq!(host("https://[::1]/").as_deref(), Some("::1"));
    assert_eq!(host("https://example.com/").as_deref(), Some("example.com"));
    assert_eq!(target_host(&"something else"), None);
}

// ---------------------------------------------------------------------------
// Against real local servers. The servers listen on 127.0.0.1, so these
// run the guard with an allowlist (or none) chosen per test.

/// Serves `/ok`, `/to?u=<url>` (a redirect) and counts connections.
async fn server() -> (SocketAddr, Arc<AtomicUsize>) {
    use axum::Router;
    use axum::extract::Query;
    use axum::response::Redirect;
    use axum::routing::get;
    use axum::serve::ListenerExt;
    use std::collections::HashMap;

    let app = Router::new().route("/ok", get(|| async { "ok" })).route(
        "/to",
        get(|Query(q): Query<HashMap<String, String>>| async move { Redirect::temporary(&q["u"]) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    let listener = listener.tap_io(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, accepted)
}

fn client(policy: &FetchPolicy) -> reqwest::Client {
    client_builder(policy, 5)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn get(policy: &FetchPolicy, url: &str) -> Result<String, reqwest::Error> {
    client(policy)
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await
}

#[tokio::test]
async fn literal_private_address_is_refused_without_connecting() {
    let (addr, accepted) = server().await;
    let err = get(&FetchPolicy::strict(), &format!("http://{addr}/ok"))
        .await
        .unwrap_err();
    assert_eq!(refused(&err), Some(Refused::PrivateNetwork), "{err:?}");
    // Refused before dialling: the server never saw a connection, so an
    // open port and a closed one look the same to the caller.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn hostname_resolving_to_loopback_is_refused() {
    let (addr, accepted) = server().await;
    let url = format!("http://localhost:{}/ok", addr.port());
    let err = get(&FetchPolicy::strict(), &url).await.unwrap_err();
    assert!(is_refused(&err), "{err:?}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 0);
    // Allowlisting the name lets it through.
    let listed = FetchPolicy::strict().with_allowlist("localhost").unwrap();
    assert_eq!(get(&listed, &url).await.unwrap(), "ok");
}

#[tokio::test]
async fn allowlisted_and_unrestricted_reach_local_servers() {
    let (addr, _) = server().await;
    let url = format!("http://{addr}/ok");
    assert_eq!(get(&FetchPolicy::unrestricted(), &url).await.unwrap(), "ok");
    let listed = FetchPolicy::strict().with_allowlist("127.0.0.0/8").unwrap();
    assert_eq!(get(&listed, &url).await.unwrap(), "ok");
}

#[tokio::test]
async fn redirect_to_private_address_is_refused() {
    let (addr, accepted) = server().await;
    let port = addr.port();
    // The test server is reached by an allowlisted name; the addresses it
    // redirects to are not allowlisted.
    let policy = FetchPolicy::strict().with_allowlist("localhost").unwrap();
    let via = |target: &str| {
        format!(
            "http://localhost:{port}/to?u={}",
            url::form_urlencoded::byte_serialize(target.as_bytes()).collect::<String>()
        )
    };
    // Sanity: the allowlisted name works and redirects are followed.
    assert_eq!(
        get(&policy, &via(&format!("http://localhost:{port}/ok")))
            .await
            .unwrap(),
        "ok"
    );
    for target in [
        // The same live server by address: would answer if it were reached.
        format!("http://127.0.0.1:{port}/ok"),
        format!("http://[::ffff:127.0.0.1]:{port}/ok"),
        "http://169.254.169.254/latest/meta-data/".to_owned(),
        "http://[::1]/".to_owned(),
        "http://10.0.0.1/".to_owned(),
    ] {
        let before = accepted.load(Ordering::SeqCst);
        let err = get(&policy, &via(&target)).await.unwrap_err();
        assert_eq!(
            refused(&err),
            Some(Refused::PrivateNetwork),
            "{target}: {err:?}"
        );
        // One connection for the first hop (or none, pooled); never one
        // for the refused hop.
        assert!(accepted.load(Ordering::SeqCst) <= before + 1);
    }
    // A redirect to a non-http scheme is not followed: the redirect itself
    // comes back.
    let res = client(&policy)
        .get(via("file:///etc/passwd"))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_redirection());
}

#[tokio::test]
async fn too_many_redirects_still_stops() {
    let (addr, _) = server().await;
    let policy = FetchPolicy::unrestricted();
    // Each hop redirects to itself.
    let mut url = format!("http://{addr}/ok");
    for _ in 0..8 {
        url = format!(
            "http://{addr}/to?u={}",
            url::form_urlencoded::byte_serialize(url.as_bytes()).collect::<String>()
        );
    }
    let err = get(&policy, &url).await.unwrap_err();
    assert!(err.is_redirect(), "{err:?}");
}
