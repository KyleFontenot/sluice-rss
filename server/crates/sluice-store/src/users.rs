use crate::{Result, Store, StoreError, User};

macro_rules! columns {
    () => {
        "id, username, password_hash, is_admin, created_at"
    };
}

impl Store {
    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        is_admin: bool,
    ) -> Result<User> {
        let mut tx = self.begin_write().await?;
        let user = sqlx::query_as::<_, User>(concat!(
            "INSERT INTO users (username, password_hash, is_admin) VALUES (?, ?, ?) RETURNING ",
            columns!(),
            ""
        ))
        .bind(username)
        .bind(password_hash)
        .bind(is_admin)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| StoreError::unique(e, "username already exists"))?;
        // Every user has at least one Feed: Miniflux clients need a category.
        sqlx::query("INSERT INTO feeds (user_id, title, position) VALUES (?, ?, 0)")
            .bind(user.id)
            .bind(crate::DEFAULT_FEED)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(user)
    }

    pub async fn user_by_username(&self, username: &str) -> Result<Option<User>> {
        Ok(sqlx::query_as::<_, User>(concat!(
            "SELECT ",
            columns!(),
            " FROM users WHERE username = ?"
        ))
        .bind(username)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn user(&self, id: i64) -> Result<User> {
        sqlx::query_as::<_, User>(concat!("SELECT ", columns!(), " FROM users WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StoreError::NotFound)
    }

    pub async fn user_count(&self) -> Result<i64> {
        let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM users")
            .fetch_one(&self.pool)
            .await?;
        Ok(n)
    }

    pub async fn set_password_hash(&self, user_id: i64, password_hash: &str) -> Result<()> {
        let done = sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(password_hash)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }
}
