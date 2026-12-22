use sluice_core::time;
use sqlx::{QueryBuilder, Sqlite};

use crate::{Entry, EntryStatus, NewEntry, Result, Store, StoreError};

macro_rules! columns {
    () => {
        "e.id, e.user_id, e.feed_id, e.guid, e.url, e.title, e.author, e.content, \
     COALESCE(e.published_at, e.created_at) AS published_at, e.created_at, e.changed_at, \
     e.status, e.starred, e.comments_url, e.enclosures"
    };
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EntryOrder {
    #[default]
    Published,
    Created,
    Changed,
    Id,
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
    pub feed_id: Option<i64>,
    pub category_id: Option<i64>,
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
#[derive(Debug, Clone, Copy)]
pub enum MarkScope {
    All,
    Feed(i64),
    Category(i64),
    Starred,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UpsertOutcome {
    pub inserted: u64,
    pub updated: u64,
}

/// Quotes each search term so user input can't use FTS5 query syntax.
fn fts_query(search: &str) -> Option<String> {
    let terms: Vec<String> = search
        .split_whitespace()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

fn push_filter(qb: &mut QueryBuilder<Sqlite>, user_id: i64, f: &EntryFilter) {
    qb.push(" FROM entries e");
    if f.category_id.is_some() {
        qb.push(" JOIN feeds f ON f.id = e.feed_id");
    }
    qb.push(" WHERE e.user_id = ").push_bind(user_id);

    if f.statuses.is_empty() {
        qb.push(" AND e.status != 'removed'");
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
    if let Some(feed_id) = f.feed_id {
        qb.push(" AND e.feed_id = ").push_bind(feed_id);
    }
    if let Some(category_id) = f.category_id {
        qb.push(" AND f.category_id = ").push_bind(category_id);
    }
    if let Some(ids) = &f.ids {
        if ids.is_empty() {
            qb.push(" AND 0");
        } else {
            qb.push(" AND e.id IN (");
            let mut sep = qb.separated(", ");
            for id in ids {
                sep.push_bind(*id);
            }
            qb.push(")");
        }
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
    /// the feed. Read state and stars are never touched by a refresh.
    pub async fn upsert_entries(
        &self,
        user_id: i64,
        feed_id: i64,
        entries: &[NewEntry],
    ) -> Result<UpsertOutcome> {
        let mut outcome = UpsertOutcome::default();
        let now = time::now_string();
        let mut tx = self.pool.begin().await?;
        for e in entries {
            let enclosures = if e.enclosures.is_empty() {
                None
            } else {
                serde_json::to_string(&e.enclosures).ok()
            };
            let inserted = sqlx::query(
                "INSERT INTO entries (user_id, feed_id, guid, url, title, author, content, published_at,
                                      comments_url, enclosures, created_at, changed_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (feed_id, guid) DO NOTHING",
            )
            .bind(user_id)
            .bind(feed_id)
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
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() == 1 {
                outcome.inserted += 1;
                continue;
            }
            let updated = sqlx::query(
                "UPDATE entries SET url = ?, title = ?, author = ?, content = ?, comments_url = ?,
                        enclosures = ?, changed_at = ?
                 WHERE feed_id = ? AND guid = ?
                   AND (url IS NOT ? OR title IS NOT ? OR author IS NOT ? OR content IS NOT ?
                        OR comments_url IS NOT ? OR enclosures IS NOT ?)",
            )
            .bind(&e.url)
            .bind(&e.title)
            .bind(&e.author)
            .bind(&e.content)
            .bind(&e.comments_url)
            .bind(&enclosures)
            .bind(&now)
            .bind(feed_id)
            .bind(&e.guid)
            .bind(&e.url)
            .bind(&e.title)
            .bind(&e.author)
            .bind(&e.content)
            .bind(&e.comments_url)
            .bind(&enclosures)
            .execute(&mut *tx)
            .await?;
            outcome.updated += updated.rows_affected();
        }
        tx.commit().await?;
        Ok(outcome)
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
        Ok(qb.build().execute(&self.pool).await?.rows_affected())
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
            MarkScope::Feed(id) => {
                qb.push(" AND feed_id = ").push_bind(id);
            }
            MarkScope::Category(id) => {
                qb.push(" AND feed_id IN (SELECT id FROM feeds WHERE category_id = ")
                    .push_bind(id)
                    .push(")");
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
