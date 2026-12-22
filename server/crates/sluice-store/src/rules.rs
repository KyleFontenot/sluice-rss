use crate::{Result, Rule, Store, StoreError};

macro_rules! columns {
    () => {
        "id, name, enabled, channel_id, feed_id, field, match_type, pattern, action, position, created_at"
    };
}

/// A rule's editable fields. Validation (field, action, regex) happens in
/// sluice-sources before this is stored.
#[derive(Debug, Clone)]
pub struct NewRule {
    pub name: String,
    pub enabled: bool,
    /// Scope: one channel, or the channels of one Feed.
    pub channel_id: Option<i64>,
    pub feed_id: Option<i64>,
    pub field: String,
    pub match_type: String,
    pub pattern: String,
    pub action: String,
    pub position: i64,
}

impl Store {
    /// The user's rules in the order they apply.
    pub async fn rules(&self, user_id: i64) -> Result<Vec<Rule>> {
        Ok(sqlx::query_as::<_, Rule>(concat!(
            "SELECT ",
            columns!(),
            " FROM rules WHERE user_id = ? ORDER BY position, id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn rule(&self, user_id: i64, id: i64) -> Result<Rule> {
        sqlx::query_as::<_, Rule>(concat!(
            "SELECT ",
            columns!(),
            " FROM rules WHERE id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    async fn check_scope(&self, user_id: i64, rule: &NewRule) -> Result<()> {
        if let Some(id) = rule.channel_id {
            self.channel(user_id, id).await?;
        }
        if let Some(id) = rule.feed_id {
            self.feed(user_id, id).await?;
        }
        Ok(())
    }

    pub async fn create_rule(&self, user_id: i64, rule: &NewRule) -> Result<Rule> {
        self.check_scope(user_id, rule).await?;
        Ok(sqlx::query_as::<_, Rule>(concat!(
            "INSERT INTO rules (user_id, name, enabled, channel_id, feed_id, field, match_type,
                                pattern, action, position)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING ",
            columns!()
        ))
        .bind(user_id)
        .bind(&rule.name)
        .bind(rule.enabled)
        .bind(rule.channel_id)
        .bind(rule.feed_id)
        .bind(&rule.field)
        .bind(&rule.match_type)
        .bind(&rule.pattern)
        .bind(&rule.action)
        .bind(rule.position)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn update_rule(&self, user_id: i64, id: i64, rule: &NewRule) -> Result<Rule> {
        self.check_scope(user_id, rule).await?;
        sqlx::query_as::<_, Rule>(concat!(
            "UPDATE rules SET name = ?, enabled = ?, channel_id = ?, feed_id = ?, field = ?,
                    match_type = ?, pattern = ?, action = ?, position = ?
             WHERE id = ? AND user_id = ? RETURNING ",
            columns!()
        ))
        .bind(&rule.name)
        .bind(rule.enabled)
        .bind(rule.channel_id)
        .bind(rule.feed_id)
        .bind(&rule.field)
        .bind(&rule.match_type)
        .bind(&rule.pattern)
        .bind(&rule.action)
        .bind(rule.position)
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::NotFound)
    }

    pub async fn delete_rule(&self, user_id: i64, id: i64) -> Result<()> {
        let done = sqlx::query("DELETE FROM rules WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }
}
