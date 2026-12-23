use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use std::collections::{HashMap, HashSet};

use crate::{Entry, EntryStatus, Ingest, NewEntry, Result, Store, StoreError};

macro_rules! columns {
    () => {
        "e.id, e.user_id, e.channel_id, e.guid, e.url, e.title, e.author, e.content, \
     COALESCE(e.published_at, e.created_at) AS published_at, e.created_at, e.changed_at, \
     e.status, e.starred, e.comments_url, e.enclosures, e.filtered_reason, e.duplicate_of, \
     e.score, e.skip_ai, e.full_text_at, e.pruned_at, e.saved_at, e.ai_state, e.ai_verdict, \
     e.ai_confidence, e.ai_reason, e.summary, e.engagement, e.thin, e.full_text_attempts, \
     e.author_avatar, e.author_handle, e.social, e.comment_count, e.video_kind, e.duration_seconds, \
     e.digest_meta, e.in_digest, e.prominence"
    };
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EntryOrder {
    #[default]
    Published,
    Created,
    Changed,
    Id,
    /// When saved for later (only meaningful with `saved: Some(true)`).
    Saved,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Direction {
    Asc,
    #[default]
    Desc,
}

/// Which entries to list. Every field narrows the result; the defaults list
/// everything that is not removed, newest first.
#[derive(Debug, Clone, Default)]
pub struct EntryFilter {
    /// Empty means unread and read (never removed).
    pub statuses: Vec<EntryStatus>,
    pub starred: Option<bool>,
    /// Saved for later.
    pub saved: Option<bool>,
    /// `Some(true)`: only the Filtered bin (any status unless `statuses` says
    /// otherwise). `Some(false)`: leave filtered entries out.
    pub filtered: Option<bool>,
    /// One channel.
    pub channel_id: Option<i64>,
    /// The channels of one Feed.
    pub feed_id: Option<i64>,
    /// Any of these channels.
    pub channel_ids: Option<Vec<i64>>,
    pub ids: Option<Vec<i64>>,
    /// Full-text search terms.
    pub search: Option<String>,
    pub published_after: Option<String>,
    pub published_before: Option<String>,
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    pub changed_after: Option<String>,
    pub changed_before: Option<String>,
    pub after_id: Option<i64>,
    pub before_id: Option<i64>,
    pub order: EntryOrder,
    pub direction: Direction,
    pub limit: Option<i64>,
    pub offset: i64,
}

/// What a mark-all-as-read applies to.
#[derive(Debug, Clone)]
pub enum MarkScope {
    All,
    Channel(i64),
    /// The channels of a Feed.
    Feed(i64),
    /// Any of these channels.
    Channels(Vec<i64>),
    Starred,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UpsertOutcome {
    pub inserted: u64,
    pub updated: u64,
}

/// Ids of newly inserted entries, by their index in the input slice.
pub type InsertedIds = Vec<(usize, i64)>;

/// Quotes each search term so user input can't use FTS5 query syntax.
fn fts_query(search: &str) -> Option<String> {
    let terms: Vec<String> = search
        .split_whitespace()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// ` AND <column> IN (ids)`; nothing matches an empty list.
fn push_id_list(qb: &mut QueryBuilder<Sqlite>, column: &str, ids: &[i64]) {
    if ids.is_empty() {
        qb.push(" AND 0");
        return;
    }
    qb.push(format!(" AND {column} IN ("));
    let mut sep = qb.separated(", ");
    for id in ids {
        sep.push_bind(*id);
    }
    qb.push(")");
}

fn push_filter(qb: &mut QueryBuilder<Sqlite>, user_id: i64, f: &EntryFilter) {
    qb.push(" FROM entries e");
    qb.push(" WHERE e.user_id = ").push_bind(user_id);

    if f.filtered == Some(true) {
        qb.push(" AND e.filtered_reason IS NOT NULL");
    } else if f.filtered == Some(false) {
        qb.push(" AND e.filtered_reason IS NULL");
    }
    if f.statuses.is_empty() {
        if f.filtered != Some(true) {
            qb.push(" AND e.status != 'removed'");
        }
    } else {
        qb.push(" AND e.status IN (");
        let mut sep = qb.separated(", ");
        for s in &f.statuses {
            sep.push_bind(s.as_str());
        }
        qb.push(")");
    }
    if let Some(starred) = f.starred {
        qb.push(" AND e.starred = ").push_bind(starred);
    }
    match f.saved {
        Some(true) => {
            qb.push(" AND e.saved_at IS NOT NULL");
        }
        Some(false) => {
            qb.push(" AND e.saved_at IS NULL");
        }
        None => {}
    }
    if let Some(channel_id) = f.channel_id {
        qb.push(" AND e.channel_id = ").push_bind(channel_id);
    }
    if let Some(feed_id) = f.feed_id {
        qb.push(" AND e.channel_id IN (SELECT channel_id FROM feed_channels WHERE feed_id = ")
            .push_bind(feed_id)
            .push(")");
    }
    if let Some(channels) = &f.channel_ids {
        push_id_list(qb, "e.channel_id", channels);
    }
    if let Some(ids) = &f.ids {
        push_id_list(qb, "e.id", ids);
    }
    if let Some(q) = f.search.as_deref().and_then(fts_query) {
        qb.push(" AND e.id IN (SELECT rowid FROM entries_fts WHERE entries_fts MATCH ")
            .push_bind(q)
            .push(")");
    }
    let published = "COALESCE(e.published_at, e.created_at)";
    for (value, sql) in [
        (&f.published_after, format!(" AND {published} > ")),
        (&f.published_before, format!(" AND {published} < ")),
        (&f.created_after, " AND e.created_at > ".to_owned()),
        (&f.created_before, " AND e.created_at < ".to_owned()),
        (&f.changed_after, " AND e.changed_at > ".to_owned()),
        (&f.changed_before, " AND e.changed_at < ".to_owned()),
    ] {
        if let Some(v) = value {
            qb.push(sql).push_bind(v.clone());
        }
    }
    if let Some(id) = f.after_id {
        qb.push(" AND e.id > ").push_bind(id);
    }
    if let Some(id) = f.before_id {
        qb.push(" AND e.id < ").push_bind(id);
    }
}

impl Store {
    /// Lists entries matching `filter`, plus the total count ignoring limit and offset.
    pub async fn entries(&self, user_id: i64, filter: &EntryFilter) -> Result<(i64, Vec<Entry>)> {
        let mut count = QueryBuilder::<Sqlite>::new("SELECT count(*)");
        push_filter(&mut count, user_id, filter);
        let (total,): (i64,) = count.build_query_as().fetch_one(&self.pool).await?;

        let mut qb = QueryBuilder::<Sqlite>::new(concat!("SELECT ", columns!()));
        push_filter(&mut qb, user_id, filter);
        let column = match filter.order {
            EntryOrder::Published => "COALESCE(e.published_at, e.created_at)",
            EntryOrder::Created => "e.created_at",
            EntryOrder::Changed => "e.changed_at",
            EntryOrder::Id => "e.id",
            EntryOrder::Saved => "COALESCE(e.saved_at, e.created_at)",
        };
        let dir = match filter.direction {
            Direction::Asc => "ASC",
            Direction::Desc => "DESC",
        };
        qb.push(format!(" ORDER BY {column} {dir}, e.id {dir}"));
        qb.push(" LIMIT ").push_bind(filter.limit.unwrap_or(-1));
        qb.push(" OFFSET ").push_bind(filter.offset.max(0));
        let rows = qb.build_query_as::<Entry>().fetch_all(&self.pool).await?;
        Ok((total, rows))
    }

    /// Ids only, for clients that page through id lists (Google Reader).
    pub async fn entry_ids(
        &self,
        user_id: i64,
        filter: &EntryFilter,
    ) -> Result<Vec<(i64, String)>> {
        let mut qb = QueryBuilder::<Sqlite>::new("SELECT e.id, e.created_at");
        push_filter(&mut qb, user_id, filter);
        let dir = match filter.direction {
            Direction::Asc => "ASC",
            Direction::Desc => "DESC",
        };
        let column = match filter.order {
            EntryOrder::Published => "COALESCE(e.published_at, e.created_at)",
            EntryOrder::Created => "e.created_at",
            EntryOrder::Changed => "e.changed_at",
            EntryOrder::Id => "e.id",
            EntryOrder::Saved => "COALESCE(e.saved_at, e.created_at)",
        };
        qb.push(format!(" ORDER BY {column} {dir}, e.id {dir}"));
        qb.push(" LIMIT ").push_bind(filter.limit.unwrap_or(-1));
        qb.push(" OFFSET ").push_bind(filter.offset.max(0));
        Ok(qb.build_query_as().fetch_all(&self.pool).await?)
    }

    pub async fn entry(&self, user_id: i64, id: i64) -> Result<Entry> {
        sqlx::query_as::<_, Entry>(concat!(
            "SELECT ",
            columns!(),
            " FROM entries e WHERE e.id = ? AND e.user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    /// Inserts new entries and refreshes changed ones, matching on guid within
    /// the channel. A new entry is stored as its `ingest` decisions say; read
    /// state and stars of existing entries are never touched by a refresh.
    /// Where the full article was extracted, the feed's version is kept apart
    /// so a refresh doesn't overwrite the article.
    pub async fn upsert_entries(
        &self,
        user_id: i64,
        channel_id: i64,
        entries: &[NewEntry],
    ) -> Result<(UpsertOutcome, InsertedIds)> {
        let mut outcome = UpsertOutcome::default();
        let mut ids = Vec::new();
        let now = time::now_string();
        let mut tx = self.begin_write().await?;
        for (index, e) in entries.iter().enumerate() {
            let enclosures = if e.enclosures.is_empty() {
                None
            } else {
                serde_json::to_string(&e.enclosures).ok()
            };
            let i = &e.ingest;
            let inserted: Option<(i64,)> = sqlx::query_as(
                "INSERT INTO entries (user_id, channel_id, guid, url, title, author, content, published_at,
                                      comments_url, enclosures, created_at, changed_at, canonical_url,
                                      content_hash, status, starred, score, filtered_reason, duplicate_of,
                                      skip_ai, engagement, thin, author_avatar, author_handle, social,
                                      comment_count)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (channel_id, guid) DO NOTHING
                 RETURNING id",
            )
            .bind(user_id)
            .bind(channel_id)
            .bind(&e.guid)
            .bind(&e.url)
            .bind(&e.title)
            .bind(&e.author)
            .bind(&e.content)
            .bind(e.published_at.as_deref().unwrap_or(&now))
            .bind(&e.comments_url)
            .bind(&enclosures)
            .bind(&now)
            .bind(&now)
            .bind(&i.canonical_url)
            .bind(&i.fingerprint)
            .bind(i.status.unwrap_or(EntryStatus::Unread).as_str())
            .bind(i.starred)
            .bind(i.score)
            .bind(&i.filtered_reason)
            .bind(i.duplicate_of)
            .bind(i.skip_ai)
            .bind(e.engagement)
            .bind(i.thin)
            .bind(&e.author_avatar)
            .bind(&e.author_handle)
            .bind(e.social)
            .bind(e.comment_count)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((id,)) = inserted {
                outcome.inserted += 1;
                ids.push((index, id));
                continue;
            }
            let updated = sqlx::query(
                "UPDATE entries SET url = ?, title = ?, author = ?, comments_url = ?, enclosures = ?,
                        content = CASE WHEN full_text_at IS NULL THEN ? ELSE content END,
                        feed_content = CASE WHEN full_text_at IS NULL THEN feed_content ELSE ? END,
                        thin = COALESCE(?, thin), changed_at = ?,
                        author_avatar = COALESCE(?, author_avatar),
                        author_handle = COALESCE(?, author_handle), social = ?
                 WHERE channel_id = ? AND guid = ? AND pruned_at IS NULL
                   AND (url IS NOT ? OR title IS NOT ? OR author IS NOT ?
                        OR (CASE WHEN full_text_at IS NULL THEN content ELSE feed_content END) IS NOT ?
                        OR comments_url IS NOT ? OR enclosures IS NOT ?
                        OR social IS NOT ?
                        OR (? IS NOT NULL AND author_avatar IS NOT ?)
                        OR (? IS NOT NULL AND author_handle IS NOT ?))",
            )
            .bind(&e.url)
            .bind(&e.title)
            .bind(&e.author)
            .bind(&e.comments_url)
            .bind(&enclosures)
            .bind(&e.content)
            .bind(&e.content)
            .bind(i.thin)
            .bind(&now)
            .bind(&e.author_avatar)
            .bind(&e.author_handle)
            .bind(e.social)
            .bind(channel_id)
            .bind(&e.guid)
            .bind(&e.url)
            .bind(&e.title)
            .bind(&e.author)
            .bind(&e.content)
            .bind(&e.comments_url)
            .bind(&enclosures)
            .bind(e.social)
            .bind(&e.author_avatar)
            .bind(&e.author_avatar)
            .bind(&e.author_handle)
            .bind(&e.author_handle)
            .execute(&mut *tx)
            .await?;
            outcome.updated += updated.rows_affected();
        }
        tx.commit().await?;
        Ok((outcome, ids))
    }

    /// Refreshes the engagement of entries the channel already has (by
    /// guid). Nothing else changes: read state, rules and AI results stay.
    /// Engagement isn't part of the sync log (it changes on every poll).
    /// Returns how many entries changed.
    pub async fn update_engagement(&self, channel_id: i64, items: &[(&str, f64)]) -> Result<u64> {
        let mut changed = 0;
        let mut tx = self.begin_write().await?;
        for (guid, engagement) in items {
            changed += sqlx::query(
                "UPDATE entries SET engagement = ?
                 WHERE channel_id = ? AND guid = ? AND engagement IS NOT ?",
            )
            .bind(engagement)
            .bind(channel_id)
            .bind(guid)
            .bind(engagement)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Refreshes the comment counts of entries the channel already has (by
    /// guid), like [`Store::update_engagement`]. Returns how many changed.
    pub async fn update_comment_counts(
        &self,
        channel_id: i64,
        items: &[(&str, i64)],
    ) -> Result<u64> {
        let mut changed = 0;
        let mut tx = self.begin_write().await?;
        for (guid, count) in items {
            changed += sqlx::query(
                "UPDATE entries SET comment_count = ?
                 WHERE channel_id = ? AND guid = ? AND comment_count IS NOT ?",
            )
            .bind(count)
            .bind(channel_id)
            .bind(guid)
            .bind(count)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Refreshes who wrote posts the channel already has (by guid): API
    /// kinds only refresh engagement otherwise, and avatars move. Unknown
    /// values (`None`) leave what is stored. Returns the entries changed.
    pub async fn update_authors(
        &self,
        channel_id: i64,
        items: &[(&str, Option<&str>, Option<&str>)],
    ) -> Result<u64> {
        let mut changed = 0;
        let mut tx = self.begin_write().await?;
        for (guid, avatar, handle) in items {
            if avatar.is_none() && handle.is_none() {
                continue;
            }
            changed += sqlx::query(
                "UPDATE entries SET author_avatar = COALESCE(?, author_avatar),
                                    author_handle = COALESCE(?, author_handle)
                 WHERE channel_id = ? AND guid = ?
                   AND ((? IS NOT NULL AND author_avatar IS NOT ?)
                        OR (? IS NOT NULL AND author_handle IS NOT ?))",
            )
            .bind(avatar)
            .bind(handle)
            .bind(channel_id)
            .bind(guid)
            .bind(avatar)
            .bind(avatar)
            .bind(handle)
            .bind(handle)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Which of `guids` the channel already has.
    pub async fn known_guids(&self, channel_id: i64, guids: &[&str]) -> Result<HashSet<String>> {
        let mut known = HashSet::new();
        for chunk in guids.chunks(500) {
            let mut qb =
                QueryBuilder::<Sqlite>::new("SELECT guid FROM entries WHERE channel_id = ");
            qb.push_bind(channel_id).push(" AND guid IN (");
            let mut sep = qb.separated(", ");
            for g in chunk {
                sep.push_bind(*g);
            }
            qb.push(")");
            let rows: Vec<(String,)> = qb.build_query_as().fetch_all(&self.pool).await?;
            known.extend(rows.into_iter().map(|(g,)| g));
        }
        Ok(known)
    }

    /// An earlier entry this one repeats: same canonical URL at any time, or
    /// the same title fingerprint first seen after `fingerprint_since`.
    /// Returns its id, channel and fingerprint.
    pub async fn find_duplicate(
        &self,
        user_id: i64,
        canonical_url: Option<&str>,
        fingerprint: Option<&str>,
        fingerprint_since: &str,
    ) -> Result<Option<(i64, i64, Option<String>)>> {
        if let Some(url) = canonical_url {
            let found = sqlx::query_as(
                "SELECT id, channel_id, content_hash FROM entries
                 WHERE user_id = ? AND canonical_url = ? AND duplicate_of IS NULL
                 ORDER BY id LIMIT 1",
            )
            .bind(user_id)
            .bind(url)
            .fetch_optional(&self.pool)
            .await?;
            if found.is_some() {
                return Ok(found);
            }
        }
        if let Some(fp) = fingerprint {
            return Ok(sqlx::query_as(
                "SELECT id, channel_id, content_hash FROM entries
                 WHERE user_id = ? AND content_hash = ? AND duplicate_of IS NULL AND created_at > ?
                 ORDER BY id LIMIT 1",
            )
            .bind(user_id)
            .bind(fp)
            .bind(fingerprint_since)
            .fetch_optional(&self.pool)
            .await?);
        }
        Ok(None)
    }

    /// Channels that carried duplicates of each of `ids`.
    pub async fn duplicate_sources(&self, ids: &[i64]) -> Result<HashMap<i64, Vec<i64>>> {
        let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
        for chunk in ids.chunks(500) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT DISTINCT duplicate_of, channel_id FROM entries WHERE duplicate_of IN (",
            );
            let mut sep = qb.separated(", ");
            for id in chunk {
                sep.push_bind(*id);
            }
            qb.push(")");
            let rows: Vec<(i64, i64)> = qb.build_query_as().fetch_all(&self.pool).await?;
            for (original, channel) in rows {
                map.entry(original).or_default().push(channel);
            }
        }
        Ok(map)
    }

    /// The channel's own version of an entry whose content was replaced by
    /// the extracted article; `None` when it never was.
    pub async fn feed_content(&self, id: i64) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT feed_content FROM entries WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(c,)| c))
    }

    /// Stores an extracted article, keeping the channel's version aside.
    pub async fn set_full_content(&self, id: i64, content: &str) -> Result<()> {
        sqlx::query(
            "UPDATE entries SET feed_content = COALESCE(feed_content, content), content = ?,
                    full_text_at = ?, changed_at = ?
             WHERE id = ?",
        )
        .bind(content)
        .bind(time::now_string())
        .bind(time::now_string())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Recent entries nobody has checked for thin content yet (stored before
    /// Sluice looked), unread or saved, oldest first. Across users.
    pub async fn entries_to_classify(
        &self,
        published_since: &str,
        limit: i64,
    ) -> Result<Vec<Entry>> {
        Ok(sqlx::query_as::<_, Entry>(concat!(
            "SELECT ",
            columns!(),
            " FROM entries e
             WHERE e.thin IS NULL AND e.full_text_at IS NULL AND e.pruned_at IS NULL
               AND e.status != 'removed' AND (e.status = 'unread' OR e.saved_at IS NOT NULL)
               AND COALESCE(e.published_at, e.created_at) >= ?
             ORDER BY e.id LIMIT ?"
        ))
        .bind(published_since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Records whether an entry is thin, and the discussion link found in
    /// its content when it had none.
    pub async fn set_thin(&self, id: i64, thin: bool, comments_url: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE entries SET thin = ?, comments_url = COALESCE(comments_url, ?) WHERE id = ?",
        )
        .bind(thin)
        .bind(comments_url)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Thin entries still waiting for their article: recent, unread or
    /// saved, tried fewer than `max_attempts` times. Newest first, as
    /// `(user_id, id)`.
    pub async fn thin_backlog(
        &self,
        published_since: &str,
        max_attempts: i64,
        limit: i64,
    ) -> Result<Vec<(i64, i64)>> {
        Ok(sqlx::query_as(
            "SELECT user_id, id FROM entries
             WHERE thin = 1 AND full_text_at IS NULL AND pruned_at IS NULL
               AND full_text_attempts < ?
               AND status != 'removed' AND (status = 'unread' OR saved_at IS NOT NULL)
               AND COALESCE(published_at, created_at) >= ?
             ORDER BY COALESCE(published_at, created_at) DESC, id DESC LIMIT ?",
        )
        .bind(max_attempts)
        .bind(published_since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Counts an automatic full-text attempt; `at_least` raises the count
    /// straight to that number (to give up on a link that isn't an article).
    pub async fn count_full_text_attempt(&self, id: i64, at_least: i64) -> Result<()> {
        sqlx::query(
            "UPDATE entries SET full_text_attempts = MAX(full_text_attempts + 1, ?) WHERE id = ?",
        )
        .bind(at_least)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Applies rule effects to an existing entry (when a rule is run over
    /// stored entries). Filtering moves the entry to the Filtered bin.
    pub async fn apply_ingest(&self, user_id: i64, id: i64, ingest: &Ingest) -> Result<()> {
        sqlx::query(
            "UPDATE entries SET
                status = COALESCE(?, status),
                starred = MAX(starred, ?),
                score = score + ?,
                skip_ai = MAX(skip_ai, ?),
                filtered_reason = COALESCE(filtered_reason, ?),
                changed_at = ?
             WHERE id = ? AND user_id = ?",
        )
        .bind(ingest.status.map(EntryStatus::as_str))
        .bind(ingest.starred)
        .bind(ingest.score)
        .bind(ingest.skip_ai)
        .bind(&ingest.filtered_reason)
        .bind(time::now_string())
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Takes an entry out of the Filtered bin as unread.
    pub async fn rescue_entry(&self, user_id: i64, id: i64) -> Result<()> {
        let done = sqlx::query(
            "UPDATE entries SET status = 'unread', filtered_reason = NULL, duplicate_of = NULL,
                    changed_at = ?
             WHERE id = ? AND user_id = ? AND filtered_reason IS NOT NULL AND pruned_at IS NULL",
        )
        .bind(time::now_string())
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Sets status and/or star on a batch of the user's entries. Unknown ids
    /// are ignored. Returns how many entries actually changed.
    pub async fn set_entries_state(
        &self,
        user_id: i64,
        ids: &[i64],
        status: Option<EntryStatus>,
        starred: Option<bool>,
    ) -> Result<u64> {
        if ids.is_empty() || (status.is_none() && starred.is_none()) {
            return Ok(0);
        }
        let mut qb = QueryBuilder::<Sqlite>::new("UPDATE entries SET changed_at = ");
        qb.push_bind(time::now_string());
        if let Some(s) = status {
            qb.push(", status = ").push_bind(s.as_str());
        }
        if let Some(st) = starred {
            qb.push(", starred = ").push_bind(st);
        }
        qb.push(" WHERE user_id = ").push_bind(user_id);
        qb.push(" AND id IN (");
        let mut sep = qb.separated(", ");
        for id in ids {
            sep.push_bind(*id);
        }
        qb.push(") AND (0");
        if let Some(s) = status {
            qb.push(" OR status != ").push_bind(s.as_str());
        }
        if let Some(st) = starred {
            qb.push(" OR starred != ").push_bind(st);
        }
        qb.push(")");
        let changed = qb.build().execute(&self.pool).await?.rows_affected();
        if status == Some(EntryStatus::Read) {
            // Reading a channel's digest reads the posts it covers.
            let mut qb =
                QueryBuilder::<Sqlite>::new("UPDATE entries SET status = 'read', changed_at = ");
            qb.push_bind(time::now_string());
            qb.push(" WHERE user_id = ").push_bind(user_id);
            qb.push(" AND status = 'unread'");
            push_id_list(&mut qb, "in_digest", ids);
            qb.build().execute(&self.pool).await?;
        }
        Ok(changed)
    }

    /// Marks unread entries in `scope` as read. With `before`, only entries
    /// first seen before that time (so items that arrived while the user was
    /// reading stay unread).
    pub async fn mark_read(
        &self,
        user_id: i64,
        scope: MarkScope,
        before: Option<&str>,
    ) -> Result<u64> {
        let mut qb =
            QueryBuilder::<Sqlite>::new("UPDATE entries SET status = 'read', changed_at = ");
        qb.push_bind(time::now_string());
        qb.push(" WHERE user_id = ").push_bind(user_id);
        qb.push(" AND status = 'unread'");
        match scope {
            MarkScope::All => {}
            MarkScope::Channel(id) => {
                qb.push(" AND channel_id = ").push_bind(id);
            }
            MarkScope::Feed(id) => {
                qb.push(
                    " AND channel_id IN (SELECT channel_id FROM feed_channels WHERE feed_id = ",
                )
                .push_bind(id)
                .push(")");
            }
            MarkScope::Channels(ids) => {
                push_id_list(&mut qb, "channel_id", &ids);
            }
            MarkScope::Starred => {
                qb.push(" AND starred = 1");
            }
        }
        if let Some(before) = before {
            qb.push(" AND created_at <= ").push_bind(before.to_owned());
        }
        Ok(qb.build().execute(&self.pool).await?.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::fts_query;

    #[test]
    fn fts_terms_are_quoted() {
        assert_eq!(
            fts_query("rust  svelte").as_deref(),
            Some("\"rust\" \"svelte\"")
        );
        assert_eq!(fts_query("a\"b OR").as_deref(), Some("\"a\"\"b\" \"OR\""));
        assert_eq!(fts_query("   "), None);
    }
}
