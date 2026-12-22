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
        ingest: Ingest::default(),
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
async fn feeds_categories_and_isolation() {
    let (store, user) = setup().await;
    let other = store.create_user("other", "hash", false).await.unwrap();
    let tech = store.create_category(user.id, "Tech").await.unwrap();
    assert_eq!(
        store
            .category_by_title_or_create(user.id, "tech")
            .await
            .unwrap()
            .id,
        tech.id
    );

    let feed = store
        .create_feed(
            user.id,
            "https://a.example/feed",
            Some("A"),
            None,
            Some(tech.id),
        )
        .await
        .unwrap();
    assert!(matches!(
        store
            .create_feed(user.id, "https://a.example/feed", None, None, None)
            .await,
        Err(StoreError::Conflict(_))
    ));
    // Another user's category cannot be used, and feeds are per user.
    assert!(
        store
            .create_feed(
                other.id,
                "https://a.example/feed",
                None,
                None,
                Some(tech.id)
            )
            .await
            .is_err()
    );
    assert!(matches!(
        store.feed(other.id, feed.id).await,
        Err(StoreError::NotFound)
    ));

    let moved = store
        .update_feed(
            user.id,
            feed.id,
            FeedUpdate {
                category_id: Some(None),
                title: Some("A2".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let uncategorized = store.default_category(user.id).await.unwrap();
    assert_eq!(
        (moved.category_id, moved.display_title()),
        (Some(uncategorized.id), "A2")
    );

    // New feeds are due immediately.
    assert_eq!(store.due_feeds(10).await.unwrap().len(), 1);
    store
        .record_fetch_ok(
            feed.id,
            Some("etag"),
            None,
            Some("https://a.example"),
            Some("Ignored"),
            "2999-01-01T00:00:00.000Z",
        )
        .await
        .unwrap();
    assert!(store.due_feeds(10).await.unwrap().is_empty());
    let f = store.feed(user.id, feed.id).await.unwrap();
    assert_eq!(f.title.as_deref(), Some("A2"), "user title is kept");
    assert_eq!(f.site_url.as_deref(), Some("https://a.example"));
    store.schedule_now(user.id, None).await.unwrap();
    assert_eq!(store.due_feeds(10).await.unwrap().len(), 1);

    // Deleting a category moves its feeds to the default one, which itself
    // can't be deleted while it holds feeds.
    store
        .update_feed(
            user.id,
            feed.id,
            FeedUpdate {
                category_id: Some(Some(tech.id)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store.delete_category(user.id, tech.id).await.unwrap();
    assert_eq!(
        store.feed(user.id, feed.id).await.unwrap().category_id,
        Some(uncategorized.id)
    );
    assert!(matches!(
        store.delete_category(user.id, uncategorized.id).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(store.categories(user.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn entry_upsert_filter_state_and_sync() {
    let (store, user) = setup().await;
    let cat = store.create_category(user.id, "Making").await.unwrap();
    let feed = store
        .create_feed(user.id, "https://w.example/feed", None, None, Some(cat.id))
        .await
        .unwrap();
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

    // Newest first by default; search; category filter.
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
                category_id: Some(cat.id),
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
            .mark_read(user.id, MarkScope::Category(cat.id), None)
            .await
            .unwrap(),
        1
    );
    let counts = store.entry_counts(user.id).await.unwrap();
    assert_eq!(
        (counts.unread.get(&feed.id), counts.read.get(&feed.id)),
        (None, Some(&2))
    );

    // The change log has everything since seq0 and the feed delete leaves tombstones.
    let changes = store.changes_since(user.id, seq0, 100).await.unwrap();
    assert!(changes.iter().all(|c| c.seq > seq0));
    store.delete_feed(user.id, feed.id).await.unwrap();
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
        .create_feed(user.id, "https://a.example/feed", None, None, None)
        .await
        .unwrap();
    let b = store
        .create_feed(user.id, "https://b.example/feed", None, None, None)
        .await
        .unwrap();
    let id = store.save_icon("h1", "image/png", b"png").await.unwrap();
    assert_eq!(
        store.save_icon("h1", "image/png", b"png").await.unwrap(),
        id
    );
    store.record_icon_check(a.id, Some(id)).await.unwrap();
    store.record_icon_check(b.id, Some(id)).await.unwrap();
    // Not finding an icon later keeps the one the feed has.
    store.record_icon_check(a.id, None).await.unwrap();
    let a = store.feed(user.id, a.id).await.unwrap();
    assert_eq!(a.icon_id, Some(id));
    assert!(a.icon_checked_at.is_some());
    let icon = store.icon(id).await.unwrap();
    assert_eq!(
        (icon.mime_type.as_str(), icon.data.as_slice()),
        ("image/png", &b"png"[..])
    );

    assert_eq!(store.prune_icons().await.unwrap(), 0);
    store.delete_feed(user.id, a.id).await.unwrap();
    store.delete_feed(user.id, b.id).await.unwrap();
    assert_eq!(store.prune_icons().await.unwrap(), 1);
    assert!(matches!(store.icon(id).await, Err(StoreError::NotFound)));
}
