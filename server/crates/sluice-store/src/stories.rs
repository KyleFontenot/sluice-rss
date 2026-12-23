//! World news stories: groups of articles from several outlets about one
//! event, and the entry each story is shown as (see migration 0017).

use std::collections::{HashMap, HashSet};

use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Result, Store};

/// A stored story.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Story {
    pub id: i64,
    pub user_id: i64,
    pub channel_id: i64,
    pub entry_id: Option<i64>,
    pub ai_headline: Option<String>,
    pub ai_summary: Option<String>,
    pub summary_members: i64,
    pub outlets_count: i64,
    /// JSON array of regions.
    pub regions: String,
    pub importance: f64,
    pub prominence: i64,
    pub update_count: i64,
    pub first_seen_at: String,
    pub updated_at: String,
}

impl Story {
    pub fn regions(&self) -> Vec<String> {
        serde_json::from_str(&self.regions).unwrap_or_default()
    }
}

/// One outlet's article in a story.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct StoryMember {
    pub story_id: i64,
    pub guid: String,
    pub outlet: String,
    pub region: String,
    pub title: String,
    pub text: String,
    pub url: String,
    /// JSON array.
    pub links: String,
    pub published_at: String,
}

impl StoryMember {
    pub fn links(&self) -> Vec<String> {
        serde_json::from_str(&self.links).unwrap_or_default()
    }
}

/// What clustering decided about a story, to store.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StoryStats {
    pub outlets_count: i64,
    pub regions: Vec<String>,
    pub importance: f64,
    pub prominence: i64,
    pub first_seen_at: String,
    pub updated_at: String,
}

/// A story's entry as rendered.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StoryEntry {
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub content: String,
    pub published_at: String,
    /// Outlets covering it (the composer ranks a channel's posts by it).
    pub engagement: f64,
    pub prominence: i64,
}

/// Whether [`Store::put_story_entry`] created the entry or changed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoryEntryChange {
    Created(i64),
    Updated(i64),
    Unchanged(i64),
}

impl Store {
    /// Which of `guids` the channel's stories already hold.
    pub async fn story_member_guids(
        &self,
        channel_id: i64,
        guids: &[&str],
    ) -> Result<HashSet<String>> {
        let mut known = HashSet::new();
        for chunk in guids.chunks(500) {
            let mut qb =
                QueryBuilder::<Sqlite>::new("SELECT guid FROM story_members WHERE channel_id = ");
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

    /// The channel's stories updated at or after `since`, with their members.
    pub async fn active_stories(
        &self,
        channel_id: i64,
        since: &str,
    ) -> Result<Vec<(Story, Vec<StoryMember>)>> {
        let stories: Vec<Story> = sqlx::query_as(
            "SELECT id, user_id, channel_id, entry_id, ai_headline, ai_summary, summary_members,
                    outlets_count, regions, importance, prominence, update_count, first_seen_at,
                    updated_at
             FROM stories WHERE channel_id = ? AND updated_at >= ? ORDER BY id",
        )
        .bind(channel_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await?;
        let ids: Vec<i64> = stories.iter().map(|s| s.id).collect();
        let mut members = self.story_members(&ids).await?;
        Ok(stories
            .into_iter()
            .map(|s| {
                let m = members.remove(&s.id).unwrap_or_default();
                (s, m)
            })
            .collect())
    }

    /// Members of each story, oldest first.
    pub async fn story_members(&self, ids: &[i64]) -> Result<HashMap<i64, Vec<StoryMember>>> {
        let mut out: HashMap<i64, Vec<StoryMember>> = HashMap::new();
        for chunk in ids.chunks(500) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT story_id, guid, outlet, region, title, text, url, links, published_at
                 FROM story_members WHERE story_id IN (",
            );
            let mut sep = qb.separated(", ");
            for id in chunk {
                sep.push_bind(*id);
            }
            qb.push(") ORDER BY published_at, guid");
            let rows: Vec<StoryMember> = qb.build_query_as().fetch_all(&self.pool).await?;
            for r in rows {
                out.entry(r.story_id).or_default().push(r);
            }
        }
        Ok(out)
    }

    pub async fn story(&self, id: i64) -> Result<Story> {
        sqlx::query_as(
            "SELECT id, user_id, channel_id, entry_id, ai_headline, ai_summary, summary_members,
                    outlets_count, regions, importance, prominence, update_count, first_seen_at,
                    updated_at
             FROM stories WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(crate::StoreError::NotFound)
    }

    /// A new, empty story.
    pub async fn create_story(
        &self,
        user_id: i64,
        channel_id: i64,
        first_seen: &str,
    ) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO stories (user_id, channel_id, first_seen_at, updated_at)
             VALUES (?, ?, ?, ?) RETURNING id",
        )
        .bind(user_id)
        .bind(channel_id)
        .bind(first_seen)
        .bind(first_seen)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Puts members into stories: new articles are added, known ones
    /// (by channel and guid) move to the given story.
    pub async fn put_story_members(&self, channel_id: i64, members: &[StoryMember]) -> Result<()> {
        let mut tx = self.begin_write().await?;
        for m in members {
            sqlx::query(
                "INSERT INTO story_members (channel_id, guid, story_id, outlet, region, title, text,
                                            url, links, published_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (channel_id, guid) DO UPDATE SET story_id = excluded.story_id
                 WHERE story_id != excluded.story_id",
            )
            .bind(channel_id)
            .bind(&m.guid)
            .bind(m.story_id)
            .bind(&m.outlet)
            .bind(&m.region)
            .bind(&m.title)
            .bind(&m.text)
            .bind(&m.url)
            .bind(&m.links)
            .bind(&m.published_at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Stores what clustering found about a story.
    pub async fn set_story_stats(&self, id: i64, s: &StoryStats) -> Result<()> {
        sqlx::query(
            "UPDATE stories SET outlets_count = ?, regions = ?, importance = ?, prominence = ?,
                                first_seen_at = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(s.outlets_count)
        .bind(serde_json::to_string(&s.regions).unwrap_or_else(|_| "[]".into()))
        .bind(s.importance)
        .bind(s.prominence)
        .bind(&s.first_seen_at)
        .bind(&s.updated_at)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Stores an AI synthesis written from `members` articles.
    pub async fn set_story_summary(
        &self,
        id: i64,
        headline: Option<&str>,
        summary: &str,
        members: i64,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE stories SET ai_headline = ?, ai_summary = ?, summary_members = ? WHERE id = ?",
        )
        .bind(headline)
        .bind(summary)
        .bind(members)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Creates or updates a story's entry (guid `story:<id>`). Read state,
    /// stars and the reading list are never touched. An update that adds
    /// outlets counts as a story update (`update_count`).
    pub async fn put_story_entry(&self, story: &Story, e: &StoryEntry) -> Result<StoryEntryChange> {
        let now = time::now_string();
        let guid = format!("story:{}", story.id);
        let mut tx = self.begin_write().await?;
        let existing: Option<(i64, f64)> = sqlx::query_as(
            "SELECT id, COALESCE(engagement, 0) FROM entries WHERE channel_id = ? AND guid = ?",
        )
        .bind(story.channel_id)
        .bind(&guid)
        .fetch_optional(&mut *tx)
        .await?;
        let change = match existing {
            None => {
                let (id,): (i64,) = sqlx::query_as(
                    "INSERT INTO entries (user_id, channel_id, guid, url, title, author, content,
                                          published_at, created_at, changed_at, status, skip_ai,
                                          engagement, prominence)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'unread', 1, ?, ?)
                     RETURNING id",
                )
                .bind(story.user_id)
                .bind(story.channel_id)
                .bind(&guid)
                .bind(&e.url)
                .bind(&e.title)
                .bind(&e.author)
                .bind(&e.content)
                .bind(&e.published_at)
                .bind(&now)
                .bind(&now)
                .bind(e.engagement)
                .bind(e.prominence)
                .fetch_one(&mut *tx)
                .await?;
                StoryEntryChange::Created(id)
            }
            Some((id, old_engagement)) => {
                let changed = sqlx::query(
                    "UPDATE entries SET url = ?, title = ?, author = ?, content = ?, published_at = ?,
                            engagement = ?, prominence = ?, changed_at = ?
                     WHERE id = ? AND (url IS NOT ? OR title IS NOT ? OR author IS NOT ?
                                       OR content IS NOT ? OR published_at IS NOT ?
                                       OR engagement IS NOT ? OR prominence IS NOT ?)",
                )
                .bind(&e.url)
                .bind(&e.title)
                .bind(&e.author)
                .bind(&e.content)
                .bind(&e.published_at)
                .bind(e.engagement)
                .bind(e.prominence)
                .bind(&now)
                .bind(id)
                .bind(&e.url)
                .bind(&e.title)
                .bind(&e.author)
                .bind(&e.content)
                .bind(&e.published_at)
                .bind(e.engagement)
                .bind(e.prominence)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                    > 0;
                if e.engagement > old_engagement {
                    sqlx::query("UPDATE stories SET update_count = update_count + 1 WHERE id = ?")
                        .bind(story.id)
                        .execute(&mut *tx)
                        .await?;
                }
                if changed {
                    StoryEntryChange::Updated(id)
                } else {
                    StoryEntryChange::Unchanged(id)
                }
            }
        };
        let id = match change {
            StoryEntryChange::Created(id)
            | StoryEntryChange::Updated(id)
            | StoryEntryChange::Unchanged(id) => id,
        };
        sqlx::query("UPDATE stories SET entry_id = ? WHERE id = ?")
            .bind(id)
            .bind(story.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(change)
    }

    /// A story merged into another: its entry (if any) gives way to the
    /// other's (removed, as a duplicate of it) and the story is deleted.
    pub async fn merge_story(&self, gone: i64, kept_entry: Option<i64>) -> Result<()> {
        let story = self.story(gone).await?;
        let mut tx = self.begin_write().await?;
        if let Some(entry) = story.entry_id {
            sqlx::query(
                "UPDATE entries SET status = 'removed', duplicate_of = ?, prominence = 0, changed_at = ?
                 WHERE id = ? AND starred = 0 AND saved_at IS NULL",
            )
            .bind(kept_entry)
            .bind(time::now_string())
            .bind(entry)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM stories WHERE id = ?")
            .bind(gone)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Lowers the prominence of the channel's story entries that are no
    /// longer among its active stories' (prominence fades with time even
    /// when nothing new is reported). Returns the entries changed.
    pub async fn fade_story_prominence(&self, channel_id: i64, since: &str) -> Result<u64> {
        Ok(sqlx::query(
            "UPDATE entries SET prominence = 0
             WHERE channel_id = ? AND prominence > 0
               AND id IN (SELECT entry_id FROM stories WHERE channel_id = ? AND updated_at < ?
                          AND entry_id IS NOT NULL)",
        )
        .bind(channel_id)
        .bind(channel_id)
        .bind(since)
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// Forgets stories not updated since `before` (their entries stay).
    pub async fn prune_stories(&self, channel_id: i64, before: &str) -> Result<u64> {
        Ok(
            sqlx::query("DELETE FROM stories WHERE channel_id = ? AND updated_at < ?")
                .bind(channel_id)
                .bind(before)
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }

    /// The stories behind entries, with their members, by entry id.
    pub async fn stories_by_entry(
        &self,
        entry_ids: &[i64],
    ) -> Result<HashMap<i64, (Story, Vec<StoryMember>)>> {
        let mut stories = Vec::new();
        for chunk in entry_ids.chunks(500) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT id, user_id, channel_id, entry_id, ai_headline, ai_summary, summary_members,
                        outlets_count, regions, importance, prominence, update_count, first_seen_at,
                        updated_at
                 FROM stories WHERE entry_id IN (",
            );
            let mut sep = qb.separated(", ");
            for id in chunk {
                sep.push_bind(*id);
            }
            qb.push(")");
            let rows: Vec<Story> = qb.build_query_as().fetch_all(&self.pool).await?;
            stories.extend(rows);
        }
        if stories.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<i64> = stories.iter().map(|s| s.id).collect();
        let mut members = self.story_members(&ids).await?;
        Ok(stories
            .into_iter()
            .filter_map(|s| {
                let m = members.remove(&s.id).unwrap_or_default();
                Some((s.entry_id?, (s, m)))
            })
            .collect())
    }

    /// Entries of `user_id` outside channel `except` with these canonical
    /// URLs (other channels' copies of an outlet's article, which a reader
    /// can open in place), by canonical URL.
    pub async fn entries_by_canonical_url(
        &self,
        user_id: i64,
        except: i64,
        urls: &[&str],
    ) -> Result<HashMap<String, i64>> {
        let mut out = HashMap::new();
        for chunk in urls.chunks(500) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "SELECT canonical_url, MIN(id) FROM entries WHERE status != 'removed' AND channel_id != ",
            );
            qb.push_bind(except);
            qb.push(" AND user_id = ")
                .push_bind(user_id)
                .push(" AND canonical_url IN (");
            let mut sep = qb.separated(", ");
            for u in chunk {
                sep.push_bind(*u);
            }
            qb.push(") GROUP BY canonical_url");
            let rows: Vec<(String, i64)> = qb.build_query_as().fetch_all(&self.pool).await?;
            out.extend(rows);
        }
        Ok(out)
    }
}
