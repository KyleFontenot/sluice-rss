use crate::*;

async fn setup() -> (Store, User) {
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "hash", true).await.unwrap();
    (store, user)
}

fn entry(guid: &str, title: &str, content: &str, published: &str) -> NewEntry {
    NewEntry {
        guid: guid.into(),
        url: format!("https://example.com/{guid}"),
        title: title.into(),
        author: None,
        content: content.into(),
        published_at: Some(published.into()),
        comments_url: None,
        enclosures: vec![],
        engagement: None,
        ingest: Ingest::default(),
        ..NewEntry::default()
    }
}

#[tokio::test]
async fn users_and_tokens() {
    let (store, user) = setup().await;
    assert!(matches!(
        store.create_user("KYLE", "x", false).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        store.user_by_username("Kyle").await.unwrap().unwrap().id,
        user.id
    );

    let id = store.create_token(user.id, "phone", "h1").await.unwrap();
    let (found, token_id) = store.authenticate_token("h1").await.unwrap().unwrap();
    assert_eq!((found.id, token_id), (user.id, id));
    assert_eq!(store.tokens(user.id).await.unwrap().len(), 1);

    store.revoke_token(user.id, id).await.unwrap();
    assert!(store.authenticate_token("h1").await.unwrap().is_none());
    assert!(matches!(
        store.revoke_token(user.id, id).await,
        Err(StoreError::NotFound)
    ));
}

#[tokio::test]
async fn channels_feeds_and_isolation() {
    let (store, user) = setup().await;
    let other = store.create_user("other", "hash", false).await.unwrap();
    // Every user starts with one Feed.
    let first = store.default_feed(user.id).await.unwrap();
    assert_eq!(first.title, DEFAULT_FEED);
    assert_eq!(store.feeds(user.id).await.unwrap().len(), 1);

    let tech = store
        .create_feed(
            user.id,
            FeedInput {
                title: Some("Tech".into()),
                ..FeedInput::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (tech.position, tech.order.as_str(), tech.use_proportions),
        (1, "diverse", true)
    );
    assert_eq!(
        store
            .feed_by_title_or_create(user.id, "tech")
            .await
            .unwrap()
            .id,
        tech.id
    );

    let channel = store
        .create_channel(user.id, "https://a.example/feed", Some("A"), None)
        .await
        .unwrap();
    assert_eq!(channel.home_feed_id, None, "a new channel is in no Feed");
    assert!(matches!(
        store
            .create_channel(user.id, "https://a.example/feed", None, None)
            .await,
        Err(StoreError::Conflict(_))
    ));
    // Another user's Feed cannot be used, and channels are per user.
    let theirs = store
        .create_channel(other.id, "https://a.example/feed", None, None)
        .await
        .unwrap();
    assert!(
        store
            .add_to_feed(other.id, tech.id, theirs.id)
            .await
            .is_err()
    );
    assert!(
        store
            .add_to_feed(user.id, tech.id, theirs.id)
            .await
            .is_err()
    );
    assert!(matches!(
        store.channel(other.id, channel.id).await,
        Err(StoreError::NotFound)
    ));

    let renamed = store
        .update_channel(
            user.id,
            channel.id,
            ChannelUpdate {
                title: Some("A2".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.display_title(), "A2");
    assert_eq!(renamed.kind_name(), "regular");

    // New channels are due immediately.
    assert_eq!(store.due_channels(10).await.unwrap().len(), 2);
    store
        .record_fetch_ok(
            channel.id,
            Some("etag"),
            None,
            Some("https://a.example"),
            Some("Ignored"),
            "2999-01-01T00:00:00.000Z",
        )
        .await
        .unwrap();
    assert_eq!(store.due_channels(10).await.unwrap().len(), 1);
    let c = store.channel(user.id, channel.id).await.unwrap();
    assert_eq!(c.title.as_deref(), Some("A2"), "user title is kept");
    assert_eq!(c.site_url.as_deref(), Some("https://a.example"));
    store.schedule_now(user.id, None).await.unwrap();
    assert_eq!(store.due_channels(10).await.unwrap().len(), 2);

    // Joining a Feed makes it the channel's home; deleting the Feed keeps
    // the channel.
    store
        .add_to_feed(user.id, tech.id, channel.id)
        .await
        .unwrap();
    assert_eq!(
        store
            .channel(user.id, channel.id)
            .await
            .unwrap()
            .home_feed_id,
        Some(tech.id)
    );
    store.delete_feed(user.id, tech.id).await.unwrap();
    let c = store.channel(user.id, channel.id).await.unwrap();
    assert_eq!(c.home_feed_id, None);
    assert!(store.memberships(user.id).await.unwrap().is_empty());
    // The last Feed can't go.
    assert!(matches!(
        store.delete_feed(user.id, first.id).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store.delete_feed(user.id, 9999).await,
        Err(StoreError::NotFound)
    ));
    assert_eq!(store.feeds(user.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn feed_settings_and_memberships() {
    let (store, user) = setup().await;
    let morning = store
        .create_feed(
            user.id,
            FeedInput {
                title: Some("Morning".into()),
                order: Some("chronological".into()),
                use_proportions: Some(false),
                ..FeedInput::default()
            },
        )
        .await
        .unwrap();
    let wood = store
        .feed_by_title_or_create(user.id, "Woodworking")
        .await
        .unwrap();
    assert!(matches!(
        store
            .create_feed(
                user.id,
                FeedInput {
                    title: Some("morning".into()),
                    ..FeedInput::default()
                }
            )
            .await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store
            .update_feed(
                user.id,
                wood.id,
                FeedInput {
                    order: Some("random".into()),
                    ..FeedInput::default()
                }
            )
            .await,
        Err(StoreError::Conflict(_))
    ));
    let wood = store
        .update_feed(
            user.id,
            wood.id,
            FeedInput {
                position: Some(-1),
                allow_quantity_overflow: Some(false),
                order: Some("strictly_diverse".into()),
                ..FeedInput::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (
            wood.position,
            wood.order.as_str(),
            wood.allow_quantity_overflow
        ),
        (-1, "strictly_diverse", false)
    );
    let titles: Vec<String> = store
        .feeds(user.id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| f.title)
        .collect();
    assert_eq!(titles, ["Woodworking", DEFAULT_FEED, "Morning"]);

    // One channel in two Feeds, with different weights.
    let a = store
        .create_channel(user.id, "https://a.example/feed", Some("A"), None)
        .await
        .unwrap();
    let b = store
        .create_channel(user.id, "https://b.example/feed", Some("B"), None)
        .await
        .unwrap();
    let m = store
        .set_membership(
            user.id,
            morning.id,
            a.id,
            MembershipUpdate {
                weight: Some(3.0),
                ..MembershipUpdate::default()
            },
        )
        .await
        .unwrap();
    assert_eq!((m.weight, m.position, m.ai_triage), (3.0, 0, None));
    store.add_to_feed(user.id, morning.id, b.id).await.unwrap();
    let m = store
        .set_membership(
            user.id,
            wood.id,
            a.id,
            MembershipUpdate {
                weight: Some(0.25),
                ai_triage: Some(Some("hide".into())),
                ..MembershipUpdate::default()
            },
        )
        .await
        .unwrap();
    assert_eq!((m.weight, m.ai_triage.as_deref()), (0.25, Some("hide")));
    // Adding again keeps the settings.
    let again = store.add_to_feed(user.id, wood.id, a.id).await.unwrap();
    assert_eq!(again, m);
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(
            store
                .set_membership(
                    user.id,
                    wood.id,
                    a.id,
                    MembershipUpdate {
                        weight: Some(bad),
                        ..MembershipUpdate::default()
                    }
                )
                .await
                .is_err()
        );
    }
    let in_morning = store.feed_memberships(user.id, morning.id).await.unwrap();
    assert_eq!(
        in_morning
            .iter()
            .map(|m| (m.channel_id, m.weight, m.position))
            .collect::<Vec<_>>(),
        [(a.id, 3.0, 0), (b.id, 1.0, 1)]
    );
    let by_channel = store.feed_ids_by_channel(user.id).await.unwrap();
    assert_eq!(by_channel[&a.id], [wood.id, morning.id], "in Feed order");
    let counts = store.feeds_with_counts(user.id).await.unwrap();
    let morning_counts = counts.iter().find(|f| f.id == morning.id).unwrap();
    assert_eq!(morning_counts.channel_count, 2);

    // The home Feed is the first joined; leaving it picks the next by
    // Feed position; moving it (Miniflux) leaves the old home.
    assert_eq!(
        store.channel(user.id, a.id).await.unwrap().home_feed_id,
        Some(morning.id)
    );
    store
        .remove_from_feed(user.id, morning.id, a.id)
        .await
        .unwrap();
    assert_eq!(
        store.channel(user.id, a.id).await.unwrap().home_feed_id,
        Some(wood.id)
    );
    assert!(matches!(
        store.remove_from_feed(user.id, morning.id, a.id).await,
        Err(StoreError::NotFound)
    ));
    store
        .move_home_feed(user.id, a.id, morning.id)
        .await
        .unwrap();
    let a_now = store.channel(user.id, a.id).await.unwrap();
    assert_eq!(a_now.home_feed_id, Some(morning.id));
    assert_eq!(
        store.feed_ids_by_channel(user.id).await.unwrap()[&a.id],
        [morning.id]
    );

    // Entries of a Feed are those of its channels; marking a Feed read
    // touches only them.
    store
        .upsert_entries(
            user.id,
            a.id,
            &[entry("1", "One", "", "2026-12-01T00:00:00.000Z")],
        )
        .await
        .unwrap();
    store
        .upsert_entries(
            user.id,
            b.id,
            &[entry("2", "Two", "", "2026-12-01T00:00:00.000Z")],
        )
        .await
        .unwrap();
    let in_feed = |feed_id| EntryFilter {
        feed_id: Some(feed_id),
        ..EntryFilter::default()
    };
    assert_eq!(
        store
            .entries(user.id, &in_feed(morning.id))
            .await
            .unwrap()
            .0,
        2
    );
    assert_eq!(
        store.entries(user.id, &in_feed(wood.id)).await.unwrap().0,
        0
    );
    assert_eq!(
        store
            .mark_read(user.id, MarkScope::Channels(vec![b.id]), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .mark_read(user.id, MarkScope::Feed(morning.id), None)
            .await
            .unwrap(),
        1
    );

    // Deleting a channel takes it out of every Feed.
    store.delete_channel(user.id, a.id).await.unwrap();
    assert_eq!(
        store
            .feed_memberships(user.id, morning.id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn change_log_records_channels_feeds_and_memberships() {
    let (store, user) = setup().await;
    let seq0 = store.latest_seq(user.id).await.unwrap();
    let feed = store
        .feed_by_title_or_create(user.id, "Tech")
        .await
        .unwrap();
    let channel = store
        .create_channel(user.id, "https://a.example/feed", None, None)
        .await
        .unwrap();
    store
        .add_to_feed(user.id, feed.id, channel.id)
        .await
        .unwrap();
    store
        .set_membership(
            user.id,
            feed.id,
            channel.id,
            MembershipUpdate {
                weight: Some(2.0),
                ..MembershipUpdate::default()
            },
        )
        .await
        .unwrap();
    store.delete_feed(user.id, feed.id).await.unwrap();
    let log: Vec<(String, i64, Option<i64>, String)> = store
        .changes_since(user.id, seq0, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (c.object_type, c.object_id, c.object_id2, c.op))
        .collect();
    let has = |t: &str, id: i64, id2: Option<i64>, op: &str| {
        log.iter()
            .any(|(a, b, c, d)| a == t && *b == id && *c == id2 && d == op)
    };
    assert!(has("feed", feed.id, None, "upsert"));
    assert!(has("channel", channel.id, None, "upsert"));
    assert!(has("membership", feed.id, Some(channel.id), "upsert"));
    assert!(has("membership", feed.id, Some(channel.id), "delete"));
    assert!(has("feed", feed.id, None, "delete"));
    // Compaction keeps one row per membership, not per Feed.
    store.compact_changes().await.unwrap();
    let left = store.changes_since(user.id, seq0, 100).await.unwrap();
    assert_eq!(
        left.iter()
            .filter(|c| c.object_type == "membership")
            .count(),
        1
    );
}

#[tokio::test]
async fn entry_upsert_filter_state_and_sync() {
    let (store, user) = setup().await;
    let cat = store
        .feed_by_title_or_create(user.id, "Making")
        .await
        .unwrap();
    let feed = store
        .create_channel(user.id, "https://w.example/feed", None, None)
        .await
        .unwrap();
    store.add_to_feed(user.id, cat.id, feed.id).await.unwrap();
    let seq0 = store.latest_seq(user.id).await.unwrap();

    let batch = vec![
        entry(
            "1",
            "Dovetail joints",
            "<p>Hand cut dovetails</p>",
            "2026-12-01T00:00:00.000Z",
        ),
        entry(
            "2",
            "Mortise and tenon",
            "<p>Strong joints</p>",
            "2026-12-02T00:00:00.000Z",
        ),
    ];
    let out = store
        .upsert_entries(user.id, feed.id, &batch)
        .await
        .unwrap()
        .0;
    assert_eq!(
        out,
        UpsertOutcome {
            inserted: 2,
            updated: 0
        }
    );
    // Same content again: nothing changes, nothing is logged.
    let seq1 = store.latest_seq(user.id).await.unwrap();
    assert_eq!(
        store
            .upsert_entries(user.id, feed.id, &batch)
            .await
            .unwrap()
            .0,
        UpsertOutcome::default()
    );
    assert_eq!(store.latest_seq(user.id).await.unwrap(), seq1);

    // Newest first by default; search; Feed filter.
    let (total, list) = store
        .entries(user.id, &EntryFilter::default())
        .await
        .unwrap();
    assert_eq!((total, list[0].guid.as_str()), (2, "2"));
    let found = store
        .entries(
            user.id,
            &EntryFilter {
                search: Some("dovetails".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(found.0, 1);
    let in_cat = store
        .entries(
            user.id,
            &EntryFilter {
                feed_id: Some(cat.id),
                limit: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!((in_cat.0, in_cat.1.len()), (2, 1));

    // Read and star; a refresh with edited content keeps that state.
    let first = list[1].id;
    assert_eq!(
        store
            .set_entries_state(user.id, &[first], Some(EntryStatus::Read), Some(true))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .set_entries_state(user.id, &[first], Some(EntryStatus::Read), None)
            .await
            .unwrap(),
        0
    );
    let edited = vec![entry(
        "1",
        "Dovetail joints (updated)",
        "<p>Hand cut dovetails</p>",
        "2026-12-01T00:00:00.000Z",
    )];
    assert_eq!(
        store
            .upsert_entries(user.id, feed.id, &edited)
            .await
            .unwrap()
            .0
            .updated,
        1
    );
    let e = store.entry(user.id, first).await.unwrap();
    assert_eq!(
        (e.status(), e.starred, e.title.as_str()),
        (EntryStatus::Read, true, "Dovetail joints (updated)")
    );

    let unread = store
        .entries(
            user.id,
            &EntryFilter {
                statuses: vec![EntryStatus::Unread],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(unread.0, 1);
    assert_eq!(
        store
            .mark_read(user.id, MarkScope::Feed(cat.id), None)
            .await
            .unwrap(),
        1
    );
    let counts = store.entry_counts(user.id).await.unwrap();
    assert_eq!(
        (counts.unread.get(&feed.id), counts.read.get(&feed.id)),
        (None, Some(&2))
    );

    // The change log has everything since seq0 and the channel delete leaves tombstones.
    let changes = store.changes_since(user.id, seq0, 100).await.unwrap();
    assert!(changes.iter().all(|c| c.seq > seq0));
    store.delete_channel(user.id, feed.id).await.unwrap();
    let after = store.changes_since(user.id, seq1, 100).await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|c| c.op == "delete" && c.object_type == "entry")
            .count(),
        2
    );
}

#[tokio::test]
async fn icons_are_shared_by_hash_and_pruned() {
    let (store, user) = setup().await;
    let a = store
        .create_channel(user.id, "https://a.example/feed", None, None)
        .await
        .unwrap();
    let b = store
        .create_channel(user.id, "https://b.example/feed", None, None)
        .await
        .unwrap();
    let id = store.save_icon("h1", "image/png", b"png").await.unwrap();
    assert_eq!(
        store.save_icon("h1", "image/png", b"png").await.unwrap(),
        id
    );
    store.record_icon_check(a.id, Some(id)).await.unwrap();
    store.record_icon_check(b.id, Some(id)).await.unwrap();
    // Not finding an icon later keeps the one the channel has.
    store.record_icon_check(a.id, None).await.unwrap();
    let a = store.channel(user.id, a.id).await.unwrap();
    assert_eq!(a.icon_id, Some(id));
    assert!(a.icon_checked_at.is_some());
    let icon = store.icon(id).await.unwrap();
    assert_eq!(
        (icon.mime_type.as_str(), icon.data.as_slice()),
        ("image/png", &b"png"[..])
    );

    assert_eq!(store.prune_icons().await.unwrap(), 0);
    store.delete_channel(user.id, a.id).await.unwrap();
    store.delete_channel(user.id, b.id).await.unwrap();
    assert_eq!(store.prune_icons().await.unwrap(), 1);
    assert!(matches!(store.icon(id).await, Err(StoreError::NotFound)));
}

/// What a database looked like before channels and Feeds (migration 0007).
const SCHEMA_0007_FIXTURE: &str = r"
INSERT INTO users (id, username, password_hash) VALUES (1, 'kyle', 'x'), (2, 'other', 'x');
INSERT INTO categories (id, user_id, title) VALUES
    (1, 1, 'Tech'), (2, 1, 'Making'), (3, 1, 'Uncategorized');
INSERT INTO feeds (id, user_id, category_id, feed_url, title, kind) VALUES
    (1, 1, 1, 'https://a.example/feed', 'Tech A', 'feed'),
    (2, 1, 1, 'https://b.example/feed', 'Tech B', 'feed'),
    (3, 1, 2, 'https://wood.example/feed', 'Wood', 'feed'),
    (4, 1, 3, 'sluice:saved', 'Saved pages', 'saved'),
    (5, 1, 3, 'sluice:digests', 'Digests', 'digest'),
    (6, 2, NULL, 'https://a.example/feed', 'Theirs', 'feed');
INSERT INTO entries (id, user_id, feed_id, guid, url, title, status, starred, saved_at) VALUES
    (1, 1, 1, 'a1', 'https://a.example/1', 'A one', 'read', 1, NULL),
    (2, 1, 1, 'a2', 'https://a.example/2', 'A two', 'unread', 0, '2026-12-01T00:00:00.000Z'),
    (3, 1, 2, 'b1', 'https://b.example/1', 'B one', 'unread', 0, NULL),
    (4, 1, 3, 'w1', 'https://wood.example/1', 'Dovetails', 'removed', 0, NULL),
    (5, 1, 3, 'w2', 'https://wood.example/2', 'Mortise', 'read', 1, '2026-12-02T00:00:00.000Z'),
    (6, 1, 4, 'p1', 'https://page.example/', 'A page', 'unread', 0, '2026-12-03T00:00:00.000Z'),
    (7, 1, 5, 'd1', '', 'Digest', 'unread', 0, NULL),
    (8, 2, 6, 'a1', 'https://a.example/1', 'A one', 'unread', 1, NULL);
INSERT INTO rules (id, user_id, name, feed_id, category_id, field, match_type, pattern, action) VALUES
    (1, 1, 'feed rule', 1, NULL, 'title', 'contains', 'x', 'mute'),
    (2, 1, 'category rule', NULL, 2, 'title', 'words', 'deal', 'mute'),
    (3, 1, 'everywhere', NULL, NULL, 'any', 'regex', '^ad', 'demote');
INSERT INTO digests (id, user_id, name, scope, feed_id, category_id) VALUES
    (1, 1, 'wood', 'feed', 3, NULL),
    (2, 1, 'tech', 'category', NULL, 1),
    (3, 1, 'all', 'all', NULL, NULL),
    (4, 1, 'hn', 'hackernews', NULL, NULL);
INSERT INTO retention (user_id, scope, scope_id, keep_read_days, expire_unread_days, keep_last, stale_after_days) VALUES
    (1, 'user', 1, 10, NULL, NULL, NULL),
    (1, 'category', 1, 20, 30, NULL, NULL),
    (1, 'feed', 1, NULL, 99, NULL, NULL),
    (1, 'category', 2, NULL, NULL, 50, NULL);
INSERT INTO ai_feedback (user_id, feed_id, entry_id, title, verdict) VALUES (1, 2, 3, 'B one', 'ad');
";

#[tokio::test]
async fn migration_0008_turns_categories_into_feeds() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .connect_with(
            SqliteConnectOptions::from_str("sqlite::memory:")
                .unwrap()
                .foreign_keys(true),
        )
        .await
        .unwrap();
    crate::MIGRATOR.run_to(7, &pool).await.unwrap();
    sqlx::raw_sql(SCHEMA_0007_FIXTURE)
        .execute(&pool)
        .await
        .unwrap();
    let count = |sql: &'static str| {
        let pool = pool.clone();
        async move {
            let (n,): (i64,) = sqlx::query_as(sql).fetch_one(&pool).await.unwrap();
            n
        }
    };
    let entries_before = count("SELECT count(*) FROM entries").await;
    let last_seq_before = count("SELECT max(seq) FROM changes").await;

    crate::MIGRATOR.run(&pool).await.unwrap();
    let store = Store { pool: pool.clone() };

    // Every entry is still there, in the same channel, with its state.
    assert_eq!(count("SELECT count(*) FROM entries").await, entries_before);
    let rows: Vec<(i64, i64, String, bool, Option<String>)> =
        sqlx::query_as("SELECT id, channel_id, status, starred, saved_at FROM entries ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let summary: Vec<(i64, i64, &str, bool, bool)> = rows
        .iter()
        .map(|(id, ch, st, star, saved)| (*id, *ch, st.as_str(), *star, saved.is_some()))
        .collect();
    assert_eq!(
        summary,
        [
            (1, 1, "read", true, false),
            (2, 1, "unread", false, true),
            (3, 2, "unread", false, false),
            (4, 3, "removed", false, false),
            (5, 3, "read", true, true),
            (6, 4, "unread", false, true),
            (7, 5, "unread", false, false),
            (8, 6, "unread", true, false),
        ]
    );

    // Each category is a Feed holding the same channels, in title order.
    let feeds = store.feeds(1).await.unwrap();
    let titles: Vec<(i64, &str, i64)> = feeds
        .iter()
        .map(|f| (f.id, f.title.as_str(), f.position))
        .collect();
    assert_eq!(
        titles,
        [(2, "Making", 0), (1, "Tech", 1), (3, "Uncategorized", 2)]
    );
    assert!(
        feeds
            .iter()
            .all(|f| f.use_proportions && f.order == "diverse" && f.allow_quantity_overflow)
    );
    let members = |feed_id| {
        let store = store.clone();
        async move {
            store
                .feed_memberships(1, feed_id)
                .await
                .unwrap()
                .iter()
                .map(|m| (m.channel_id, m.weight, m.position))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(members(1).await, [(1, 1.0, 0), (2, 1.0, 1)]);
    assert_eq!(members(2).await, [(3, 1.0, 0)]);
    // The pseudo-channels are in no Feed.
    assert_eq!(members(3).await, []);
    let homes: Vec<(i64, Option<i64>, String)> = store
        .channels(1)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (c.id, c.home_feed_id, c.kind_name().to_owned()))
        .collect();
    assert_eq!(
        homes,
        [
            (5, None, "digest".into()),
            (4, None, "saved".into()),
            (1, Some(1), "regular".into()),
            (2, Some(1), "regular".into()),
            (3, Some(2), "regular".into()),
        ]
    );
    // A user without categories gets a Feed; their uncategorised channel
    // is in none.
    let theirs = store.feeds(2).await.unwrap();
    assert_eq!(theirs.len(), 1);
    assert_eq!(theirs[0].title, DEFAULT_FEED);
    assert_eq!(store.channel(2, 6).await.unwrap().home_feed_id, None);

    // Rules keep their scope.
    let rules: Vec<(i64, Option<i64>, Option<i64>, String)> = store
        .rules(1)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.id, r.channel_id, r.feed_id, r.match_type))
        .collect();
    assert_eq!(
        rules,
        [
            (1, Some(1), None, "contains".into()),
            (2, None, Some(2), "words".into()),
            (3, None, None, "regex".into()),
        ]
    );

    // Digests: feed -> channel, category -> feed.
    let digests: Vec<(i64, String, Option<i64>, Option<i64>)> = store
        .digests(1)
        .await
        .unwrap()
        .into_iter()
        .map(|d| (d.id, d.scope, d.channel_id, d.feed_id))
        .collect();
    assert_eq!(
        digests,
        [
            (1, "channel".into(), Some(3), None),
            (2, "feed".into(), None, Some(1)),
            (3, "all".into(), None, None),
            (4, "hackernews".into(), None, None),
        ]
    );
    // Retention: category policies now sit on the category's channels, under
    // their own settings; effective values are what they were.
    let effective = |id| {
        let store = store.clone();
        async move {
            let channel = store.channel(1, id).await.unwrap();
            store.effective_retention(&channel).await.unwrap()
        }
    };
    let a = effective(1).await;
    assert_eq!(
        (a.keep_read_days, a.expire_unread_days, a.keep_last),
        (Some(20), Some(99), Some(0))
    );
    let b = effective(2).await;
    assert_eq!(
        (b.keep_read_days, b.expire_unread_days),
        (Some(20), Some(30))
    );
    let w = effective(3).await;
    assert_eq!((w.keep_read_days, w.keep_last), (Some(10), Some(50)));
    assert_eq!(
        count("SELECT count(*) FROM retention WHERE scope NOT IN ('user', 'channel')").await,
        0
    );

    // AI feedback follows its channel.
    assert_eq!(store.feedback_examples(2, 5).await.unwrap().len(), 1);

    // Old sync cursors must start over; a sync from 0 sees every channel,
    // Feed and membership.
    assert!(store.tombstone_floor().await.unwrap() > last_seq_before);
    let log = store.changes_since(1, 0, 1000).await.unwrap();
    for (kind, n) in [("channel", 5), ("feed", 3), ("membership", 3)] {
        assert_eq!(
            log.iter()
                .filter(|c| c.object_type == kind && c.op == "upsert")
                .map(|c| (c.object_id, c.object_id2))
                .collect::<std::collections::HashSet<_>>()
                .len(),
            n,
            "{kind}"
        );
    }

    // Migration 0016 then turned them into digest mode (channel scope) and
    // briefing channels (the rest; no Hacker News channel here).
    store.migrate_legacy_digests().await.unwrap();
    assert_eq!(store.digest_migrated_to(1).await.unwrap(), Some(3));
    assert!(store.channel_digest(3).await.unwrap().unwrap().enabled);
    for id in [2, 3, 4] {
        let to = store.digest_migrated_to(id).await.unwrap().unwrap();
        let c = store.channel(1, to).await.unwrap();
        assert_eq!(
            (c.kind.as_str(), c.channel_type.as_str()),
            ("digest", "briefing")
        );
    }
    assert!(store.latest_seq(1).await.unwrap() > last_seq_before);

    // Foreign keys point at the renamed tables: nothing dangles, and
    // deleting a channel still takes its entries with it.
    let dangling: Vec<(String, i64, String, i64)> = sqlx::query_as("PRAGMA foreign_key_check")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(dangling.is_empty(), "{dangling:?}");
    store.delete_channel(1, 3).await.unwrap();
    assert_eq!(
        count("SELECT count(*) FROM entries").await,
        entries_before - 2
    );
    assert_eq!(members(2).await, []);
    assert_eq!(count("SELECT count(*) FROM digests WHERE id = 1").await, 0);

    // The schema works as a fresh one does.
    let new_channel = store
        .create_channel(1, "https://new.example/feed", None, None)
        .await
        .unwrap();
    store.add_to_feed(1, 2, new_channel.id).await.unwrap();
    store
        .upsert_entries(
            1,
            new_channel.id,
            &[entry(
                "n",
                "New",
                "<p>fresh text</p>",
                "2026-12-20T00:00:00.000Z",
            )],
        )
        .await
        .unwrap();
    let found = store
        .entries(
            1,
            &EntryFilter {
                search: Some("fresh".into()),
                feed_id: Some(2),
                ..EntryFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(found.0, 1);
}

#[tokio::test]
async fn stream_posts_page_by_key_even_within_one_second() {
    let (store, user) = setup().await;
    let channel = store
        .create_typed_channel(
            user.id,
            "https://news.ycombinator.com/#hackernews",
            Some("HN"),
            None,
            "hackernews",
            Some("{\"list\":\"front\"}"),
        )
        .await
        .unwrap();
    assert_eq!(channel.channel_type, "hackernews");
    // Several entries in the same second, inserted so that millisecond
    // order and id order disagree.
    let mut entries = Vec::new();
    for i in 0..9 {
        let ms = 900 - i * 100;
        let published = format!("2026-12-20T10:00:0{}.{ms:03}Z", i / 4);
        let mut e = entry(&format!("g{i}"), &format!("t{i}"), "x", &published);
        e.engagement = Some(f64::from(i * 10));
        entries.push(e);
    }
    store
        .upsert_entries(user.id, channel.id, &entries)
        .await
        .unwrap();
    let all = store
        .channel_posts(channel.id, None, 100, StreamFilter::default())
        .await
        .unwrap();
    assert_eq!(all.len(), 9);
    assert!(
        all.windows(2)
            .all(|w| (w[0].published, w[0].id) > (w[1].published, w[1].id))
    );
    // Paging in small batches gives the same sequence.
    for batch in 1..5 {
        let mut paged = Vec::new();
        let mut before = None;
        loop {
            let page = store
                .channel_posts(channel.id, before, batch, StreamFilter::default())
                .await
                .unwrap();
            let Some(last) = page.last() else { break };
            before = Some((last.published, last.id));
            paged.extend(page);
        }
        assert_eq!(paged, all, "batch {batch}");
    }

    // Engagement refreshes leave read state alone.
    let first = all.last().unwrap().id;
    store
        .set_entries_state(user.id, &[first], Some(EntryStatus::Read), None)
        .await
        .unwrap();
    let guid = store.entry(user.id, first).await.unwrap().guid;
    let changed = store
        .update_engagement(channel.id, &[(guid.as_str(), 999.0)])
        .await
        .unwrap();
    assert_eq!(changed, 1);
    let e = store.entry(user.id, first).await.unwrap();
    assert_eq!((e.engagement, e.status()), (Some(999.0), EntryStatus::Read));

    // Hiding by AI verdict.
    store
        .set_ai_verdict(first, "ad", 0.9, "deal", None)
        .await
        .unwrap();
    let hidden = store
        .channel_posts(
            channel.id,
            None,
            100,
            StreamFilter {
                hide_confidence: Some(0.8),
                ..StreamFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(hidden.len(), 8);
    let since = store
        .channel_posts_since(
            channel.id,
            "2026-12-20T10:00:01.000Z",
            StreamFilter::default(),
        )
        .await
        .unwrap();
    assert_eq!(since.len(), 5);
}

#[tokio::test]
async fn integrations_and_reddit_device_id() {
    let (store, user) = setup().await;
    assert_eq!(
        store.integration(user.id, REDDIT_CLIENT_ID).await.unwrap(),
        None
    );
    store
        .set_integration(user.id, REDDIT_CLIENT_ID, Some("abc"))
        .await
        .unwrap();
    assert_eq!(
        store
            .integration(user.id, REDDIT_CLIENT_ID)
            .await
            .unwrap()
            .as_deref(),
        Some("abc")
    );
    let device = store.reddit_device_id(user.id).await.unwrap();
    assert!((20..=30).contains(&device.len()), "{device}");
    assert_eq!(store.reddit_device_id(user.id).await.unwrap(), device);
    store
        .set_integration(user.id, REDDIT_CLIENT_ID, None)
        .await
        .unwrap();
    assert_eq!(
        store.integration(user.id, REDDIT_CLIENT_ID).await.unwrap(),
        None
    );
}

/// Regression: several channels stored at once on a fresh pool (as right
/// after startup) failed with "database is locked" at once, whatever the
/// busy timeout, when a write transaction began with a read lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_wait_for_each_other() {
    let dir = std::env::temp_dir().join(format!(
        "sluice-busy-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sluice.db");
    let store = Store::open(&path).await.unwrap();
    let user = store.create_user("kyle", "hash", true).await.unwrap();
    let mut channels = Vec::new();
    for i in 0..8 {
        let url = format!("https://example.com/{i}.xml");
        channels.push(
            store
                .create_channel(user.id, &url, None, None)
                .await
                .unwrap(),
        );
    }
    drop(store);
    for round in 0..3 {
        // A fresh pool each round: new connections prepare statements anew.
        let store = Store::open(&path).await.unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        for c in &channels {
            let (store, channel_id) = (store.clone(), c.id);
            tasks.spawn(async move {
                let entries: Vec<NewEntry> = (0..40)
                    .map(|j| {
                        let guid = format!("{round}-{j}");
                        entry(&guid, "Title", &"text ".repeat(500), "2026-01-01T00:00:00Z")
                    })
                    .collect();
                store.upsert_entries(1, channel_id, &entries).await?;
                store
                    .record_fetch_ok(channel_id, None, None, None, None, "2030-01-01T00:00:00Z")
                    .await
            });
        }
        while let Some(done) = tasks.join_next().await {
            done.unwrap().unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn busy_errors_are_recognised() {
    assert!(!StoreError::NotFound.is_busy());
    assert!(StoreError::Database(sqlx::Error::PoolTimedOut).is_busy());
}
