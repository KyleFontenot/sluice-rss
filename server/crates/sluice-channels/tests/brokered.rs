//! Recognising Instagram, TikTok and Reddit input read through a data
//! provider (no network).

use sluice_channels::{
    ChannelConfig, ChannelError, ChannelKind, Confidence, FetchState, RedditConfig, recognize,
};

fn first(input: &str) -> sluice_channels::Candidate {
    recognize(input)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("nothing for {input:?}"))
}

#[test]
fn instagram_inputs() {
    for input in [
        "https://www.instagram.com/nasa/",
        "instagram.com/nasa",
        "https://instagram.com/NASA?hl=en",
        "ig:nasa",
        "instagram:@nasa",
        "@nasa on instagram",
        "nasa on Instagram",
    ] {
        let c = first(input);
        let ChannelConfig::Instagram(ig) = &c.spec.config else {
            panic!("{input}: {c:?}");
        };
        assert_eq!(ig.handle, "nasa", "{input}");
        assert_eq!(c.confidence, Confidence::High);
        assert_eq!(
            c.spec.site_url.as_deref(),
            Some("https://www.instagram.com/nasa/")
        );
    }
    // A post or reel link is not an account.
    assert!(
        recognize("https://www.instagram.com/p/C8aBcDeFgHi/")
            .iter()
            .all(|c| c.spec.kind() != ChannelKind::Instagram)
    );
}

#[test]
fn tiktok_inputs() {
    for input in [
        "https://www.tiktok.com/@nasa",
        "tiktok.com/@nasa/video/7375000000000000000",
        "tiktok:nasa",
        "@nasa on tiktok",
    ] {
        let c = first(input);
        let ChannelConfig::Tiktok(t) = &c.spec.config else {
            panic!("{input}: {c:?}");
        };
        assert_eq!(t.handle, "nasa", "{input}");
    }
}

#[tokio::test]
async fn brokered_kinds_never_fetch_directly() {
    let http = sluice_channels::default_client();
    for input in ["ig:nasa", "tiktok:nasa"] {
        let spec = first(input).spec;
        let err = sluice_channels::fetch(&spec, &http, &FetchState::default())
            .await
            .unwrap_err();
        assert!(matches!(err, ChannelError::Unsupported(_)), "{err:?}");
    }
    // Reddit with a provider resolves offline; without one it is set aside.
    let mut c = RedditConfig::subreddit("rust");
    let plain = sluice_channels::Candidate {
        spec: sluice_channels::ChannelSpec::new(ChannelConfig::Reddit(c.clone())),
        label: String::new(),
        confidence: Confidence::High,
    };
    assert!(matches!(
        sluice_channels::resolve(&plain, &http).await,
        Err(ChannelError::Unsupported(_))
    ));
    c.broker = Some("auto".into());
    let with = sluice_channels::Candidate {
        spec: sluice_channels::ChannelSpec::new(ChannelConfig::Reddit(c)),
        ..plain
    };
    let spec = sluice_channels::resolve(&with, &http).await.unwrap();
    assert_eq!(
        spec.site_url.as_deref(),
        Some("https://www.reddit.com/r/rust/")
    );
    assert!(matches!(
        sluice_channels::fetch(&spec, &http, &FetchState::default()).await,
        Err(ChannelError::Unsupported(_))
    ));
}

#[test]
fn identity_ignores_broker_and_interval() {
    let mut a = RedditConfig::subreddit("Rust");
    let mut b = RedditConfig::subreddit("rust");
    b.broker = Some("anyapi".into());
    b.interval_hours = Some(12);
    a.broker = None;
    assert_eq!(
        sluice_channels::lookup_keys(&ChannelConfig::Reddit(a)),
        sluice_channels::lookup_keys(&ChannelConfig::Reddit(b))
    );
}
