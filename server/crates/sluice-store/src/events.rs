//! Event channels: what each checker remembers between checks (see
//! migration 0021). Their posts are cards ([`crate::NewCard`]).

use sluice_core::time;

use crate::{Result, Store};

impl Store {
    /// What an event channel's checker remembered (JSON).
    pub async fn event_state(&self, channel_id: i64) -> Result<Option<String>> {
        Ok(
            sqlx::query_as::<_, (String,)>("SELECT state FROM event_state WHERE channel_id = ?")
                .bind(channel_id)
                .fetch_optional(&self.pool)
                .await?
                .map(|(s,)| s),
        )
    }

    /// Stores (or with `None` forgets) an event channel's state.
    pub async fn set_event_state(&self, channel_id: i64, state: Option<&str>) -> Result<()> {
        match state {
            Some(s) => {
                sqlx::query(
                    "INSERT INTO event_state (channel_id, state, updated_at) VALUES (?, ?, ?)
                     ON CONFLICT (channel_id) DO UPDATE SET state = excluded.state,
                         updated_at = excluded.updated_at",
                )
                .bind(channel_id)
                .bind(s)
                .bind(time::now_string())
                .execute(&self.pool)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM event_state WHERE channel_id = ?")
                    .bind(channel_id)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }
}
