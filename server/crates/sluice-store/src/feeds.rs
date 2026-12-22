use serde::Serialize;

use crate::{Category, Result, Store, StoreError};

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct CategoryWithCounts {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub feed_count: i64,
    pub unread_count: i64,
}

/// Title of the category feeds land in when none is given. Every feed has a
/// category, because Miniflux clients assume so.
pub const DEFAULT_CATEGORY: &str = "Uncategorized";

impl Store {
    pub async fn default_category(&self, user_id: i64) -> Result<Category> {
        self.category_by_title_or_create(user_id, DEFAULT_CATEGORY)
            .await
    }

    pub async fn categories(&self, user_id: i64) -> Result<Vec<Category>> {
        Ok(sqlx::query_as::<_, Category>(
            "SELECT id, user_id, title FROM categories WHERE user_id = ? ORDER BY title COLLATE NOCASE",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn categories_with_counts(&self, user_id: i64) -> Result<Vec<CategoryWithCounts>> {
        Ok(sqlx::query_as::<_, CategoryWithCounts>(
            "SELECT c.id, c.user_id, c.title,
                    (SELECT count(*) FROM feeds f WHERE f.category_id = c.id) AS feed_count,
                    (SELECT count(*) FROM entries e JOIN feeds f ON f.id = e.feed_id
                      WHERE f.category_id = c.id AND e.status = 'unread') AS unread_count
             FROM categories c WHERE c.user_id = ? ORDER BY c.title COLLATE NOCASE",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn category(&self, user_id: i64, id: i64) -> Result<Category> {
        sqlx::query_as::<_, Category>(
            "SELECT id, user_id, title FROM categories WHERE id = ? AND user_id = ?",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn create_category(&self, user_id: i64, title: &str) -> Result<Category> {
        sqlx::query_as::<_, Category>(
            "INSERT INTO categories (user_id, title) VALUES (?, ?) RETURNING id, user_id, title",
        )
        .bind(user_id)
        .bind(title.trim())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "a category with this title already exists"))
    }

    /// Finds a category by title (case-insensitive) or creates it.
    pub async fn category_by_title_or_create(&self, user_id: i64, title: &str) -> Result<Category> {
        let title = title.trim();
        if let Some(found) = sqlx::query_as::<_, Category>(
            "SELECT id, user_id, title FROM categories WHERE user_id = ? AND title = ? COLLATE NOCASE",
        )
        .bind(user_id)
        .bind(title)
        .fetch_optional(&self.pool)
        .await?
        {
            return Ok(found);
        }
        self.create_category(user_id, title).await
    }

    pub async fn rename_category(&self, user_id: i64, id: i64, title: &str) -> Result<Category> {
        sqlx::query_as::<_, Category>(
            "UPDATE categories SET title = ? WHERE id = ? AND user_id = ? RETURNING id, user_id, title",
        )
        .bind(title.trim())
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| StoreError::unique(e, "a category with this title already exists"))?
        .ok_or(StoreError::NotFound)
    }

    /// Deletes a category. Its feeds are kept and move to the default
    /// category, which can't be deleted while it holds feeds.
    pub async fn delete_category(&self, user_id: i64, id: i64) -> Result<()> {
        let category = self.category(user_id, id).await?;
        let (feeds,): (i64,) = sqlx::query_as("SELECT count(*) FROM feeds WHERE category_id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        if feeds > 0 {
            if category.title.eq_ignore_ascii_case(DEFAULT_CATEGORY) {
                return Err(StoreError::Conflict(format!(
                    "move the feeds out of {DEFAULT_CATEGORY} before deleting it"
                )));
            }
            let fallback = self.default_category(user_id).await?;
            sqlx::query("UPDATE feeds SET category_id = ? WHERE category_id = ?")
                .bind(fallback.id)
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        sqlx::query("DELETE FROM categories WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
