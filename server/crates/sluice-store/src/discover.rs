//! Discover: the candidate pool (sources and their posts, shared by every
//! user), editions, reactions and interest edits (see migration 0024 and
//! the `sluice-discover` crate).

use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Result, Store, StoreError};

/// A source in the candidate pool.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct DiscoverSource {
    pub id: i64,
    pub key: String,
    /// `catalog` or `linked`.
    pub origin: String,
    pub kind: String,
    pub title: String,
    pub input: String,
    /// The resolved channel spec (JSON), once resolved.
    pub spec: Option<String>,
    pub site_url: String,
    pub description: String,
    /// JSON array of interest ids.
    pub interests: String,
    /// JSON array.
    pub tags: String,
    pub posts_per_week: f64,
    pub icon_url: Option<String>,
    pub fetch_state: Option<String>,
    pub next_check_at: String,
    pub last_checked_at: Option<String>,
    pub last_error: Option<String>,
    pub error_count: i64,
    pub disabled: bool,
    pub created_at: String,
}

impl DiscoverSource {
    pub fn interests(&self) -> Vec<String> {
        serde_json::from_str(&self.interests).unwrap_or_default()
    }
    pub fn tags(&self) -> Vec<String> {
        serde_json::from_str(&self.tags).unwrap_or_default()
    }
}

/// A source to add to the pool or update.
#[derive(Debug, Clone, Default)]
pub struct NewDiscoverSource {
    pub key: String,
    pub origin: String,
    pub kind: String,
    pub title: String,
    pub input: String,
    pub site_url: String,
    pub description: String,
    pub interests: Vec<String>,
    pub tags: Vec<String>,
    pub posts_per_week: f64,
}

/// A candidate post to store.
#[derive(Debug, Clone, Default)]
pub struct NewDiscoverPost {
    pub guid: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub author_handle: Option<String>,
    pub author_avatar: Option<String>,
    pub content: String,
    pub social: bool,
    pub image: Option<String>,
    pub comments_url: Option<String>,
    /// JSON array.
    pub enclosures: String,
    /// JSON object.
    pub extra: Option<String>,
    pub engagement: Option<f64>,
    pub comment_count: Option<i64>,
    pub words: i64,
    /// JSON array.
    pub keywords: String,
    pub published_at: String,
}

/// A stored candidate post with its source's essentials.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct DiscoverPost {
    pub id: i64,
    pub source_id: i64,
    pub guid: String,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub author_handle: Option<String>,
    pub author_avatar: Option<String>,
    pub content: String,
    pub full_content: Option<String>,
    pub social: bool,
    pub image: Option<String>,
    pub comments_url: Option<String>,
    pub enclosures: String,
    pub extra: Option<String>,
    pub engagement: Option<f64>,
    pub comment_count: Option<i64>,
    pub words: i64,
    pub keywords: String,
    pub published_at: String,
    pub fetched_at: String,
    pub source_key: String,
    pub source_title: String,
    pub source_kind: String,
    pub source_interests: String,
    pub source_site_url: String,
    pub source_icon_url: Option<String>,
    pub source_origin: String,
}

impl DiscoverPost {
    pub fn keywords(&self) -> Vec<String> {
        serde_json::from_str(&self.keywords).unwrap_or_default()
    }
    pub fn interests(&self) -> Vec<String> {
        serde_json::from_str(&self.source_interests).unwrap_or_default()
    }
}

macro_rules! post_columns {
    () => {
        "p.id, p.source_id, p.guid, p.url, p.title, p.author, p.author_handle,
    p.author_avatar, p.content, p.full_content, p.social, p.image, p.comments_url, p.enclosures,
    p.extra, p.engagement, p.comment_count, p.words, p.keywords, p.published_at, p.fetched_at,
    s.key AS source_key, s.title AS source_title, s.kind AS source_kind,
    s.interests AS source_interests, s.site_url AS source_site_url,
    s.icon_url AS source_icon_url, s.origin AS source_origin"
    };
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Edition {
    pub id: i64,
    pub user_id: i64,
    pub number: i64,
    pub created_at: String,
    pub explore: f64,
    pub seed: i64,
}

/// One story of an edition.
#[derive(Debug, Clone, PartialEq)]
pub struct EditionItem {
    pub position: i64,
    pub mode: String,
    /// JSON.
    pub reason: String,
    pub score: f64,
    pub post: DiscoverPost,
}

/// An item to store in a new edition.
#[derive(Debug, Clone)]
pub struct NewEditionItem {
    pub post_id: i64,
    pub mode: String,
    pub reason: String,
    pub score: f64,
}

/// A reaction to store.
#[derive(Debug, Clone, Default)]
pub struct NewSignal {
    pub kind: String,
    pub value: f64,
    pub post_id: Option<i64>,
    pub source_id: Option<i64>,
    pub source_key: Option<String>,
    pub entry_id: Option<i64>,
    pub channel_id: Option<i64>,
    pub title: String,
    /// JSON array of [feature, weight].
    pub features: String,
    /// Defaults to now.
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct SignalRow {
    pub id: i64,
    pub kind: String,
    pub value: f64,
    pub post_id: Option<i64>,
    pub source_id: Option<i64>,
    pub source_key: Option<String>,
    pub entry_id: Option<i64>,
    pub channel_id: Option<i64>,
    pub title: String,
    pub features: String,
    pub created_at: String,
}

/// A user's relation to a source.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct UserSource {
    pub source_id: i64,
    pub state: String,
    pub channel_id: Option<i64>,
    pub changed_at: String,
}

/// A source found through a user's channels.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct SourceLink {
    pub source_id: i64,
    pub from_title: String,
    pub mentions: i64,
}

/// The size of the pool.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize)]
pub struct PoolStats {
    pub sources: i64,
    pub fetched: i64,
    pub posts: i64,
}

/// What pruning removed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DiscoverPrune {
    pub posts: u64,
    pub editions: u64,
    pub signals: u64,
}

/// Posts kept per source.
pub const POSTS_PER_SOURCE: i64 = 30;
/// Candidate posts are kept this long after publication…
pub const KEEP_POSTS_DAYS: i64 = 28;
/// …unless an edition of this age or newer shows them.
pub const KEEP_EDITIONS_DAYS: i64 = 60;
/// Signals older than this no longer count (see the model).
pub const KEEP_SIGNALS_DAYS: i64 = 240;

fn days_ago(days: i64) -> String {
    time::format(time::now() - chrono::Duration::days(days))
}

impl Store {
    // ---- sources -----------------------------------------------------------

    /// Brings the catalog's sources into the pool: new ones are added,
    /// changed ones updated (a changed input forgets the resolved spec), and
    /// catalog sources no longer listed are disabled. Returns how many
    /// sources the catalog has.
    pub async fn sync_discover_catalog(&self, sources: &[NewDiscoverSource]) -> Result<usize> {
        let now = time::now_string();
        let mut tx = self.begin_write().await?;
        for s in sources {
            sqlx::query(
                "INSERT INTO discover_sources (key, origin, kind, title, input, site_url, description,
                     interests, tags, posts_per_week, created_at)
                 VALUES (?, 'catalog', ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (key) DO UPDATE SET
                     spec = CASE WHEN discover_sources.input = excluded.input
                                  AND discover_sources.kind = excluded.kind
                             THEN discover_sources.spec ELSE NULL END,
                     kind = excluded.kind, title = excluded.title, input = excluded.input,
                     site_url = excluded.site_url, description = excluded.description,
                     interests = excluded.interests, tags = excluded.tags,
                     posts_per_week = excluded.posts_per_week,
                     disabled = CASE WHEN discover_sources.error_count >= 8
                                THEN discover_sources.disabled ELSE 0 END",
            )
            .bind(&s.key)
            .bind(&s.kind)
            .bind(&s.title)
            .bind(&s.input)
            .bind(&s.site_url)
            .bind(&s.description)
            .bind(serde_json::to_string(&s.interests).unwrap_or_default())
            .bind(serde_json::to_string(&s.tags).unwrap_or_default())
            .bind(s.posts_per_week)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        let mut q: QueryBuilder<Sqlite> = QueryBuilder::new(
            "UPDATE discover_sources SET disabled = 1 WHERE origin = 'catalog' AND key NOT IN (",
        );
        let mut sep = q.separated(", ");
        sep.push_bind("");
        for s in sources {
            sep.push_bind(&s.key);
        }
        q.push(")");
        q.build().execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(sources.len())
    }

    /// Adds a source found through `user_id`'s channels (or finds it by
    /// key) and records the link. Returns its id.
    pub async fn add_linked_source(
        &self,
        user_id: i64,
        source: &NewDiscoverSource,
        from_title: &str,
        mentions: i64,
    ) -> Result<i64> {
        let now = time::now_string();
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT INTO discover_sources (key, origin, kind, title, input, site_url, description,
                 interests, tags, posts_per_week, created_at)
             VALUES (?, 'linked', ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(&source.key)
        .bind(&source.kind)
        .bind(&source.title)
        .bind(&source.input)
        .bind(&source.site_url)
        .bind(&source.description)
        .bind(serde_json::to_string(&source.interests).unwrap_or_default())
        .bind(serde_json::to_string(&source.tags).unwrap_or_default())
        .bind(source.posts_per_week)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let (id,): (i64,) = sqlx::query_as("SELECT id FROM discover_sources WHERE key = ?")
            .bind(&source.key)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO discover_source_links (user_id, source_id, from_title, mentions, found_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (user_id, source_id) DO UPDATE SET
                 from_title = excluded.from_title,
                 mentions = MAX(discover_source_links.mentions, excluded.mentions)",
        )
        .bind(user_id)
        .bind(id)
        .bind(from_title)
        .bind(mentions)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Every enabled source.
    pub async fn discover_sources(&self) -> Result<Vec<DiscoverSource>> {
        Ok(sqlx::query_as::<_, DiscoverSource>(
            "SELECT * FROM discover_sources WHERE disabled = 0 ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn discover_source(&self, id: i64) -> Result<DiscoverSource> {
        sqlx::query_as::<_, DiscoverSource>("SELECT * FROM discover_sources WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// Enabled sources due a check, never-checked ones first.
    pub async fn due_discover_sources(&self, limit: i64) -> Result<Vec<DiscoverSource>> {
        Ok(sqlx::query_as::<_, DiscoverSource>(
            "SELECT * FROM discover_sources WHERE disabled = 0 AND next_check_at <= ?
             ORDER BY last_checked_at IS NOT NULL, next_check_at, id LIMIT ?",
        )
        .bind(time::now_string())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Records a successful check of a source.
    pub async fn discover_source_checked(
        &self,
        id: i64,
        spec: Option<&str>,
        fetch_state: Option<&str>,
        icon_url: Option<&str>,
        next_check_at: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE discover_sources SET spec = COALESCE(?, spec), fetch_state = ?,
                 icon_url = COALESCE(?, icon_url), next_check_at = ?, last_checked_at = ?,
                 last_error = NULL, error_count = 0
             WHERE id = ?",
        )
        .bind(spec)
        .bind(fetch_state)
        .bind(icon_url)
        .bind(next_check_at)
        .bind(time::now_string())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records a failed check; `disable` takes the source out of the pool.
    pub async fn discover_source_failed(
        &self,
        id: i64,
        error: &str,
        next_check_at: &str,
        disable: bool,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE discover_sources SET last_error = ?, error_count = error_count + 1,
                 next_check_at = ?, last_checked_at = ?, disabled = MAX(disabled, ?)
             WHERE id = ?",
        )
        .bind(error)
        .bind(next_check_at)
        .bind(time::now_string())
        .bind(disable)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Makes sources due now (warming the pool up for a first edition).
    pub async fn discover_sources_due_now(&self, ids: &[i64]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut q: QueryBuilder<Sqlite> =
            QueryBuilder::new("UPDATE discover_sources SET next_check_at = ");
        // Before every other due source (new ones are due since 1970), so
        // the next poll takes these.
        q.push_bind("0000-01-01T00:00:00.000Z");
        q.push(" WHERE last_checked_at IS NULL AND id IN (");
        let mut sep = q.separated(", ");
        for id in ids {
            sep.push_bind(*id);
        }
        q.push(")");
        q.build().execute(&self.pool).await?;
        Ok(())
    }

    pub async fn discover_pool_stats(&self) -> Result<PoolStats> {
        let (sources, fetched): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(last_checked_at IS NOT NULL AND error_count = 0), 0)
             FROM discover_sources WHERE disabled = 0",
        )
        .fetch_one(&self.pool)
        .await?;
        let (posts,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM discover_posts")
            .fetch_one(&self.pool)
            .await?;
        Ok(PoolStats {
            sources,
            fetched,
            posts,
        })
    }

    // ---- posts -------------------------------------------------------------

    /// Stores a source's posts: new ones are inserted, known ones get their
    /// engagement refreshed. Returns how many were new.
    pub async fn insert_discover_posts(
        &self,
        source_id: i64,
        posts: &[NewDiscoverPost],
    ) -> Result<usize> {
        let now = time::now_string();
        let mut new = 0;
        let mut tx = self.begin_write().await?;
        for p in posts {
            let r = sqlx::query(
                "INSERT INTO discover_posts (source_id, guid, url, title, author, author_handle,
                     author_avatar, content, social, image, comments_url, enclosures, extra,
                     engagement, comment_count, words, keywords, published_at, fetched_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (source_id, guid) DO NOTHING",
            )
            .bind(source_id)
            .bind(&p.guid)
            .bind(&p.url)
            .bind(&p.title)
            .bind(&p.author)
            .bind(&p.author_handle)
            .bind(&p.author_avatar)
            .bind(&p.content)
            .bind(p.social)
            .bind(&p.image)
            .bind(&p.comments_url)
            .bind(&p.enclosures)
            .bind(&p.extra)
            .bind(p.engagement)
            .bind(p.comment_count)
            .bind(p.words)
            .bind(&p.keywords)
            .bind(&p.published_at)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            if r.rows_affected() > 0 {
                new += 1;
            } else if p.engagement.is_some() || p.comment_count.is_some() {
                sqlx::query(
                    "UPDATE discover_posts SET engagement = COALESCE(?, engagement),
                         comment_count = COALESCE(?, comment_count)
                     WHERE source_id = ? AND guid = ?",
                )
                .bind(p.engagement)
                .bind(p.comment_count)
                .bind(source_id)
                .bind(&p.guid)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(new)
    }

    pub async fn discover_post(&self, id: i64) -> Result<DiscoverPost> {
        sqlx::query_as::<_, DiscoverPost>(concat!(
            "SELECT ",
            post_columns!(),
            " FROM discover_posts p JOIN discover_sources s ON s.id = p.source_id
             WHERE p.id = ?"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn set_discover_full_content(&self, id: i64, html: &str) -> Result<()> {
        sqlx::query("UPDATE discover_posts SET full_content = ? WHERE id = ?")
            .bind(html)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The posts that may go in `user_id`'s next edition: published since
    /// `since`, from enabled sources the user neither follows nor hid (the
    /// catalog's, and those found through their own channels), not in their
    /// last `recent_editions` editions and not reacted to; at most
    /// `per_source` newest per source.
    pub async fn discover_candidates(
        &self,
        user_id: i64,
        since: &str,
        recent_editions: i64,
        per_source: i64,
    ) -> Result<Vec<DiscoverPost>> {
        Ok(sqlx::query_as::<_, DiscoverPost>(concat!(
            "SELECT * FROM (
                 SELECT ",
            post_columns!(),
            ",
                     ROW_NUMBER() OVER (PARTITION BY p.source_id ORDER BY p.published_at DESC) AS rn
                 FROM discover_posts p JOIN discover_sources s ON s.id = p.source_id
                 WHERE p.published_at >= ? AND s.disabled = 0
                   AND (s.origin = 'catalog' OR EXISTS (SELECT 1 FROM discover_source_links l
                        WHERE l.user_id = ? AND l.source_id = s.id))
                   AND NOT EXISTS (SELECT 1 FROM discover_user_sources u
                        WHERE u.user_id = ? AND u.source_id = s.id AND u.state IN ('followed', 'hidden'))
                   AND NOT EXISTS (SELECT 1 FROM discover_signals g
                        WHERE g.user_id = ? AND g.post_id = p.id)
                   AND p.id NOT IN (SELECT i.post_id FROM discover_edition_items i
                        WHERE i.edition_id IN (SELECT id FROM discover_editions
                            WHERE user_id = ? ORDER BY number DESC LIMIT ?))
             ) WHERE rn <= ?"
        ))
        .bind(since)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(recent_editions)
        .bind(per_source)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Recent posts of one source, newest first.
    pub async fn discover_source_posts(
        &self,
        source_id: i64,
        limit: i64,
    ) -> Result<Vec<DiscoverPost>> {
        Ok(sqlx::query_as::<_, DiscoverPost>(concat!(
            "SELECT ",
            post_columns!(),
            " FROM discover_posts p JOIN discover_sources s ON s.id = p.source_id
             WHERE p.source_id = ? ORDER BY p.published_at DESC LIMIT ?"
        ))
        .bind(source_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    // ---- editions ----------------------------------------------------------

    /// Stores a new edition for `user_id`, numbered after their last.
    pub async fn create_edition(
        &self,
        user_id: i64,
        explore: f64,
        seed: i64,
        items: &[NewEditionItem],
    ) -> Result<Edition> {
        let mut tx = self.begin_write().await?;
        let (number,): (i64,) = sqlx::query_as(
            "SELECT COALESCE(MAX(number), 0) + 1 FROM discover_editions WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        let edition = sqlx::query_as::<_, Edition>(
            "INSERT INTO discover_editions (user_id, number, created_at, explore, seed)
             VALUES (?, ?, ?, ?, ?) RETURNING *",
        )
        .bind(user_id)
        .bind(number)
        .bind(time::now_string())
        .bind(explore)
        .bind(seed)
        .fetch_one(&mut *tx)
        .await?;
        for (i, item) in items.iter().enumerate() {
            sqlx::query(
                "INSERT INTO discover_edition_items (edition_id, position, post_id, mode, reason, score)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(edition.id)
            .bind(i64::try_from(i).unwrap_or(i64::MAX))
            .bind(item.post_id)
            .bind(&item.mode)
            .bind(&item.reason)
            .bind(item.score)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(edition)
    }

    pub async fn latest_edition(&self, user_id: i64) -> Result<Option<Edition>> {
        Ok(sqlx::query_as::<_, Edition>(
            "SELECT * FROM discover_editions WHERE user_id = ? ORDER BY number DESC LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn edition(&self, user_id: i64, id: i64) -> Result<Edition> {
        sqlx::query_as::<_, Edition>("SELECT * FROM discover_editions WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    /// A user's editions, newest first.
    pub async fn editions(&self, user_id: i64, limit: i64) -> Result<Vec<Edition>> {
        Ok(sqlx::query_as::<_, Edition>(
            "SELECT * FROM discover_editions WHERE user_id = ? ORDER BY number DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn edition_items(&self, edition_id: i64) -> Result<Vec<EditionItem>> {
        #[derive(sqlx::FromRow)]
        struct Row {
            position: i64,
            mode: String,
            reason: String,
            item_score: f64,
            #[sqlx(flatten)]
            post: DiscoverPost,
        }
        let rows = sqlx::query_as::<_, Row>(concat!(
            "SELECT i.position, i.mode, i.reason, i.score AS item_score, ",
            post_columns!(),
            "
             FROM discover_edition_items i
             JOIN discover_posts p ON p.id = i.post_id
             JOIN discover_sources s ON s.id = p.source_id
             WHERE i.edition_id = ? ORDER BY i.position"
        ))
        .bind(edition_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| EditionItem {
                position: r.position,
                mode: r.mode,
                reason: r.reason,
                score: r.item_score,
                post: r.post,
            })
            .collect())
    }

    /// Whether anyone has used Discover since `since` (the pool is only
    /// polled then).
    pub async fn discover_used_since(&self, since: &str) -> Result<bool> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM (SELECT 1 FROM discover_editions WHERE created_at >= ? LIMIT 1)",
        )
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        Ok(n > 0)
    }

    /// Users who used Discover since `since`.
    pub async fn discover_users_since(&self, since: &str) -> Result<Vec<i64>> {
        Ok(sqlx::query_as::<_, (i64,)>(
            "SELECT DISTINCT user_id FROM discover_editions WHERE created_at >= ?",
        )
        .bind(since)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|(id,)| id)
        .collect())
    }

    // ---- signals -----------------------------------------------------------

    pub async fn add_discover_signals(&self, user_id: i64, signals: &[NewSignal]) -> Result<()> {
        if signals.is_empty() {
            return Ok(());
        }
        let now = time::now_string();
        let mut tx = self.begin_write().await?;
        for s in signals {
            sqlx::query(
                "INSERT INTO discover_signals (user_id, kind, value, post_id, source_id, source_key,
                     entry_id, channel_id, title, features, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(user_id)
            .bind(&s.kind)
            .bind(s.value)
            .bind(s.post_id)
            .bind(s.source_id)
            .bind(&s.source_key)
            .bind(s.entry_id)
            .bind(s.channel_id)
            .bind(&s.title)
            .bind(&s.features)
            .bind(s.created_at.as_deref().unwrap_or(&now))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Signals since `since`, oldest first.
    pub async fn discover_signals(&self, user_id: i64, since: &str) -> Result<Vec<SignalRow>> {
        Ok(sqlx::query_as::<_, SignalRow>(
            "SELECT id, kind, value, post_id, source_id, source_key, entry_id, channel_id, title,
                 features, created_at
             FROM discover_signals WHERE user_id = ? AND created_at >= ? ORDER BY created_at, id",
        )
        .bind(user_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Takes back explicit reactions of these kinds to a post (a thumb
    /// pressed again). Returns how many went.
    pub async fn remove_discover_signals(
        &self,
        user_id: i64,
        post_id: i64,
        kinds: &[&str],
    ) -> Result<u64> {
        let mut q: QueryBuilder<Sqlite> =
            QueryBuilder::new("DELETE FROM discover_signals WHERE user_id = ");
        q.push_bind(user_id);
        q.push(" AND post_id = ");
        q.push_bind(post_id);
        q.push(" AND kind IN (");
        let mut sep = q.separated(", ");
        for k in kinds {
            sep.push_bind(*k);
        }
        q.push(")");
        Ok(q.build().execute(&self.pool).await?.rows_affected())
    }

    /// Takes back signals of these kinds about a source (a hide undone).
    pub async fn remove_source_signals(
        &self,
        user_id: i64,
        source_id: i64,
        kinds: &[&str],
    ) -> Result<u64> {
        let mut q: QueryBuilder<Sqlite> =
            QueryBuilder::new("DELETE FROM discover_signals WHERE user_id = ");
        q.push_bind(user_id);
        q.push(" AND source_id = ");
        q.push_bind(source_id);
        q.push(" AND post_id IS NULL AND kind IN (");
        let mut sep = q.separated(", ");
        for k in kinds {
            sep.push_bind(*k);
        }
        q.push(")");
        Ok(q.build().execute(&self.pool).await?.rows_affected())
    }

    /// The kinds of reaction the user gave each of `post_ids`.
    pub async fn discover_reactions(
        &self,
        user_id: i64,
        post_ids: &[i64],
    ) -> Result<Vec<(i64, String)>> {
        if post_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut q: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT DISTINCT post_id, kind FROM discover_signals WHERE user_id = ",
        );
        q.push_bind(user_id);
        q.push(" AND post_id IN (");
        let mut sep = q.separated(", ");
        for id in post_ids {
            sep.push_bind(*id);
        }
        q.push(")");
        Ok(q.build_query_as::<(i64, String)>()
            .fetch_all(&self.pool)
            .await?)
    }

    // ---- the user's sources, edits, adaptive feeds ---------------------------

    pub async fn set_user_source(
        &self,
        user_id: i64,
        source_id: i64,
        state: &str,
        channel_id: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO discover_user_sources (user_id, source_id, state, channel_id, changed_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (user_id, source_id) DO UPDATE SET state = excluded.state,
                 channel_id = excluded.channel_id, changed_at = excluded.changed_at",
        )
        .bind(user_id)
        .bind(source_id)
        .bind(state)
        .bind(channel_id)
        .bind(time::now_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn clear_user_source(&self, user_id: i64, source_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM discover_user_sources WHERE user_id = ? AND source_id = ?")
            .bind(user_id)
            .bind(source_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn user_sources(&self, user_id: i64) -> Result<Vec<UserSource>> {
        Ok(sqlx::query_as::<_, UserSource>(
            "SELECT source_id, state, channel_id, changed_at FROM discover_user_sources
             WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn source_links(&self, user_id: i64) -> Result<Vec<SourceLink>> {
        Ok(sqlx::query_as::<_, SourceLink>(
            "SELECT source_id, from_title, mentions FROM discover_source_links WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn interest_edits(&self, user_id: i64) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as::<_, (String, String)>(
            "SELECT feature, action FROM discover_interest_edits WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Mutes or boosts a feature; `None` clears the edit.
    pub async fn set_interest_edit(
        &self,
        user_id: i64,
        feature: &str,
        action: Option<&str>,
    ) -> Result<()> {
        match action {
            Some(action) => {
                sqlx::query(
                    "INSERT INTO discover_interest_edits (user_id, feature, action, created_at)
                     VALUES (?, ?, ?, ?)
                     ON CONFLICT (user_id, feature) DO UPDATE SET action = excluded.action,
                         created_at = excluded.created_at",
                )
                .bind(user_id)
                .bind(feature)
                .bind(action)
                .bind(time::now_string())
                .execute(&self.pool)
                .await?;
            }
            None => {
                sqlx::query(
                    "DELETE FROM discover_interest_edits WHERE user_id = ? AND feature = ?",
                )
                .bind(user_id)
                .bind(feature)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// Forgets everything Discover learned about a user: reactions, edits,
    /// editions, hidden sources and dismissed prompts (followed sources
    /// stay followed).
    pub async fn forget_discover(&self, user_id: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        for sql in [
            "DELETE FROM discover_signals WHERE user_id = ?",
            "DELETE FROM discover_interest_edits WHERE user_id = ?",
            "DELETE FROM discover_editions WHERE user_id = ?",
            "DELETE FROM discover_user_sources WHERE user_id = ? AND state != 'followed'",
        ] {
            sqlx::query(sql).bind(user_id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn adaptive_feeds(&self, user_id: i64) -> Result<Vec<i64>> {
        Ok(sqlx::query_as::<_, (i64,)>(
            "SELECT feed_id FROM discover_adaptive_feeds WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|(id,)| id)
        .collect())
    }

    /// Turns adaptive proportions on or off for a Feed (checked to be the
    /// user's).
    pub async fn set_adaptive_feed(&self, user_id: i64, feed_id: i64, on: bool) -> Result<()> {
        self.feed(user_id, feed_id).await?;
        if on {
            sqlx::query(
                "INSERT INTO discover_adaptive_feeds (user_id, feed_id, enabled_at) VALUES (?, ?, ?)
                 ON CONFLICT (feed_id) DO NOTHING",
            )
            .bind(user_id)
            .bind(feed_id)
            .bind(time::now_string())
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query("DELETE FROM discover_adaptive_feeds WHERE user_id = ? AND feed_id = ?")
                .bind(user_id)
                .bind(feed_id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Engagement signals on the user's own entries of these channels since
    /// `since`: (channel_id, value, created_at).
    pub async fn channel_engagement(
        &self,
        user_id: i64,
        since: &str,
    ) -> Result<Vec<(i64, f64, String)>> {
        Ok(sqlx::query_as::<_, (i64, f64, String)>(
            "SELECT channel_id, value, created_at FROM discover_signals
             WHERE user_id = ? AND channel_id IS NOT NULL AND created_at >= ?",
        )
        .bind(user_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Recently starred or saved entries of the user's own channels, for the
    /// interest model: (id, channel_id, title, start of content, starred,
    /// saved, changed_at).
    #[allow(clippy::type_complexity)]
    pub async fn favourite_entries(
        &self,
        user_id: i64,
        since: &str,
        limit: i64,
    ) -> Result<Vec<(i64, i64, String, String, bool, bool, String)>> {
        Ok(sqlx::query_as(
            "SELECT id, channel_id, title, substr(content, 1, 3000), starred, saved_at IS NOT NULL,
                 COALESCE(saved_at, changed_at)
             FROM entries WHERE user_id = ? AND (starred = 1 OR saved_at IS NOT NULL)
                 AND COALESCE(saved_at, changed_at) >= ?
             ORDER BY COALESCE(saved_at, changed_at) DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Recent entries' content from the user's channels, for finding the
    /// sites they link to: (channel_id, content).
    pub async fn recent_entry_contents(
        &self,
        user_id: i64,
        since: &str,
        limit: i64,
    ) -> Result<Vec<(i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT channel_id, content FROM entries WHERE user_id = ? AND published_at >= ?
             ORDER BY published_at DESC LIMIT ?",
        )
        .bind(user_id)
        .bind(since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    // ---- probes and pruning --------------------------------------------------

    /// Whether `address` was probed for a feed in the last `days` days.
    pub async fn probed_recently(&self, address: &str, days: i64) -> Result<bool> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM discover_probes WHERE address = ? AND probed_at >= ?",
        )
        .bind(address)
        .bind(days_ago(days))
        .fetch_one(&self.pool)
        .await?;
        Ok(n > 0)
    }

    pub async fn record_probe(&self, address: &str, found_key: Option<&str>) -> Result<()> {
        sqlx::query(
            "INSERT INTO discover_probes (address, probed_at, found_key) VALUES (?, ?, ?)
             ON CONFLICT (address) DO UPDATE SET probed_at = excluded.probed_at,
                 found_key = excluded.found_key",
        )
        .bind(address)
        .bind(time::now_string())
        .bind(found_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drops old candidate posts (unless a recent edition shows them),
    /// posts beyond [`POSTS_PER_SOURCE`] per source, old editions (each
    /// user keeps their latest) and signals past the model's horizon.
    pub async fn prune_discover(&self) -> Result<DiscoverPrune> {
        let mut tx = self.begin_write().await?;
        let editions = sqlx::query(
            "DELETE FROM discover_editions WHERE created_at < ?
             AND id NOT IN (SELECT MAX(id) FROM discover_editions GROUP BY user_id)",
        )
        .bind(days_ago(KEEP_EDITIONS_DAYS))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let mut posts = sqlx::query(
            "DELETE FROM discover_posts WHERE published_at < ?
             AND id NOT IN (SELECT post_id FROM discover_edition_items)",
        )
        .bind(days_ago(KEEP_POSTS_DAYS))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        posts += sqlx::query(
            "DELETE FROM discover_posts WHERE id IN (
                 SELECT id FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY source_id
                     ORDER BY published_at DESC) AS rn FROM discover_posts) WHERE rn > ?)
             AND id NOT IN (SELECT post_id FROM discover_edition_items)",
        )
        .bind(POSTS_PER_SOURCE)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let signals = sqlx::query("DELETE FROM discover_signals WHERE created_at < ?")
            .bind(days_ago(KEEP_SIGNALS_DAYS))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        sqlx::query("DELETE FROM discover_probes WHERE probed_at < ?")
            .bind(days_ago(90))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(DiscoverPrune {
            posts,
            editions,
            signals,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store_with_user() -> (Store, i64) {
        let store = Store::open_in_memory().await.unwrap();
        let user = store.create_user("me", "x", false).await.unwrap();
        (store, user.id)
    }

    fn source(key: &str) -> NewDiscoverSource {
        NewDiscoverSource {
            key: key.into(),
            origin: "catalog".into(),
            kind: "rss".into(),
            title: key.to_uppercase(),
            input: format!("https://{key}.example/feed"),
            interests: vec!["space".into()],
            ..NewDiscoverSource::default()
        }
    }

    fn post(guid: &str, published: &str) -> NewDiscoverPost {
        NewDiscoverPost {
            guid: guid.into(),
            url: format!("https://x.example/{guid}"),
            title: format!("Post {guid}"),
            enclosures: "[]".into(),
            keywords: "[\"rocket\"]".into(),
            published_at: published.into(),
            ..NewDiscoverPost::default()
        }
    }

    #[tokio::test]
    async fn catalog_sync_posts_editions_and_candidates() {
        let (store, user) = store_with_user().await;
        assert_eq!(
            store
                .sync_discover_catalog(&[source("a"), source("b")])
                .await
                .unwrap(),
            2
        );
        let sources = store.discover_sources().await.unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].interests(), ["space"]);
        // Dropping one from the catalog disables it.
        store.sync_discover_catalog(&[source("a")]).await.unwrap();
        assert_eq!(store.discover_sources().await.unwrap().len(), 1);
        let a = sources[0].id;
        store
            .discover_source_checked(a, Some("{}"), None, None, "2099-01-01T00:00:00.000Z")
            .await
            .unwrap();
        assert!(store.due_discover_sources(10).await.unwrap().is_empty());

        let now = time::now_string();
        let new = store
            .insert_discover_posts(
                a,
                &[
                    post("1", &now),
                    post("2", &now),
                    post("3", "2000-01-01T00:00:00.000Z"),
                ],
            )
            .await
            .unwrap();
        assert_eq!(new, 3);
        assert_eq!(
            store
                .insert_discover_posts(a, &[post("1", &now)])
                .await
                .unwrap(),
            0
        );
        let since = days_ago(14);
        let c = store.discover_candidates(user, &since, 3, 5).await.unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].source_key, "a");
        assert_eq!(c[0].keywords(), ["rocket"]);

        let ed = store
            .create_edition(
                user,
                0.5,
                7,
                &[NewEditionItem {
                    post_id: c[0].id,
                    mode: "explore".into(),
                    reason: "{}".into(),
                    score: 0.0,
                }],
            )
            .await
            .unwrap();
        assert_eq!(ed.number, 1);
        assert_eq!(
            store.edition_items(ed.id).await.unwrap()[0].post.id,
            c[0].id
        );
        assert_eq!(store.latest_edition(user).await.unwrap().unwrap().id, ed.id);
        // Shown in a recent edition: not a candidate again.
        assert_eq!(
            store
                .discover_candidates(user, &since, 3, 5)
                .await
                .unwrap()
                .len(),
            1
        );

        // Reacted to: not a candidate; hidden source: none.
        store
            .add_discover_signals(
                user,
                &[NewSignal {
                    kind: "more".into(),
                    value: 3.0,
                    post_id: Some(c[1].id),
                    source_id: Some(a),
                    features: "[]".into(),
                    ..NewSignal::default()
                }],
            )
            .await
            .unwrap();
        assert!(
            store
                .discover_candidates(user, &since, 3, 5)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.discover_reactions(user, &[c[1].id]).await.unwrap(),
            [(c[1].id, "more".to_owned())]
        );
        assert_eq!(
            store
                .remove_discover_signals(user, c[1].id, &["more"])
                .await
                .unwrap(),
            1
        );
        store
            .set_user_source(user, a, "hidden", None)
            .await
            .unwrap();
        assert!(
            store
                .discover_candidates(user, &since, 3, 5)
                .await
                .unwrap()
                .is_empty()
        );
        store.clear_user_source(user, a).await.unwrap();
        assert_eq!(
            store
                .discover_candidates(user, &since, 3, 5)
                .await
                .unwrap()
                .len(),
            1
        );

        // Pruning keeps what an edition shows and drops the old post.
        let pruned = store.prune_discover().await.unwrap();
        assert_eq!(pruned.posts, 1);
        assert!(store.discover_post(c[0].id).await.is_ok());

        store
            .set_interest_edit(user, "t:space", Some("mute"))
            .await
            .unwrap();
        assert_eq!(
            store.interest_edits(user).await.unwrap(),
            [("t:space".to_owned(), "mute".to_owned())]
        );
        store.forget_discover(user).await.unwrap();
        assert!(store.interest_edits(user).await.unwrap().is_empty());
        assert!(store.latest_edition(user).await.unwrap().is_none());
        assert!(!store.discover_used_since(&since).await.unwrap());
    }

    #[tokio::test]
    async fn linked_sources_are_per_user() {
        let (store, user) = store_with_user().await;
        let other = store.create_user("other", "x", false).await.unwrap().id;
        let mut s = source("blog");
        s.key = "linked:blog.example".into();
        s.origin = "linked".into();
        let id = store
            .add_linked_source(user, &s, "Kottke", 3)
            .await
            .unwrap();
        assert_eq!(
            store
                .add_linked_source(user, &s, "Kottke", 2)
                .await
                .unwrap(),
            id
        );
        assert_eq!(store.source_links(user).await.unwrap()[0].mentions, 3);
        let now = time::now_string();
        store
            .insert_discover_posts(id, &[post("1", &now)])
            .await
            .unwrap();
        let since = days_ago(14);
        assert_eq!(
            store
                .discover_candidates(user, &since, 3, 5)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            store
                .discover_candidates(other, &since, 3, 5)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!store.probed_recently("blog.example", 30).await.unwrap());
        store
            .record_probe("blog.example", Some("linked:blog.example"))
            .await
            .unwrap();
        assert!(store.probed_recently("blog.example", 30).await.unwrap());
    }
}
