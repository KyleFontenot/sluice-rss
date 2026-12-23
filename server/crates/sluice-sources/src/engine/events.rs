//! Event channels (page watcher, price tracker, webhook, releases,
//! earthquakes; see `sluice-events` and migration 0021). A check stores its
//! posts as cards (an entry plus structured data, updated in place by
//! guid) and what to remember in `event_state`. Like cards, events skip the
//! feed pipeline (dedup, rules, full text): Sluice wrote them.

use sluice_core::time;
use sluice_events::{Context, EventConfig, EventError, EventItem, Keys};
use sluice_store::{Channel, NewCard, NewEntry, StoreError};

use super::{Engine, IconHint, RefreshOutcome};

/// Event posts never stop being current: `expires_at` only matters for
/// dashboard cards.
const NEVER: &str = "9999-12-31T23:59:59.000Z";

impl Engine {
    /// The user's keys for event sources (`/api/v1/events/integrations`).
    pub async fn event_keys(&self, user_id: i64) -> Result<Keys, StoreError> {
        Ok(Keys {
            github_token: self
                .store
                .integration(user_id, sluice_events::GITHUB_TOKEN_KEY)
                .await?,
            keepa: self
                .store
                .integration(user_id, sluice_events::KEEPA_KEY)
                .await?,
        })
    }

    /// Stores event posts; returns how many were new and how many updated.
    pub async fn store_event_items(
        &self,
        channel: &Channel,
        items: &[EventItem],
    ) -> Result<(u64, u64), StoreError> {
        let (mut inserted, mut updated) = (0, 0);
        let now = time::now();
        for item in items {
            let entry = NewEntry {
                guid: item.guid.clone(),
                url: if item.url.is_empty() {
                    channel
                        .site_url
                        .clone()
                        .unwrap_or_else(|| channel.feed_url.clone())
                } else {
                    item.url.clone()
                },
                title: item.title.clone(),
                content: item.html.clone(),
                published_at: Some(time::format(item.published.min(now))),
                ..NewEntry::default()
            };
            let data = item.data.to_string();
            let (_, new) = self
                .store
                .store_card(
                    channel.user_id,
                    channel.id,
                    &NewCard {
                        entry: &entry,
                        card_type: &item.item_type,
                        period: &item.guid,
                        data: &data,
                        expires_at: NEVER,
                        notable: item.notable,
                    },
                )
                .await?;
            if new {
                inserted += 1;
            } else {
                updated += 1;
            }
        }
        Ok((inserted, updated))
    }

    /// Checks an event channel and stores what it found.
    pub(super) async fn check_event(&self, channel: &Channel) -> (RefreshOutcome, IconHint) {
        let config = channel
            .config
            .as_deref()
            .and_then(|c| serde_json::from_str(c).ok())
            .ok_or_else(|| EventError::invalid("event channel without a config"))
            .and_then(|json| EventConfig::from_parts(&channel.channel_type, json));
        let config = match config {
            Ok(c) => c,
            Err(e) => return (self.event_failed(channel, &e).await, None),
        };
        let loaded = async {
            let keys = self.event_keys(channel.user_id).await?;
            let state = self.store.event_state(channel.id).await?;
            Ok::<_, StoreError>((keys, state))
        }
        .await;
        let (keys, state) = match loaded {
            Ok(l) => l,
            Err(e) => return (self.database_failed(channel, &e).await, None),
        };
        let state = state.and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        let ctx = Context {
            http: sluice_events::client(),
            now: time::now(),
            keys: &keys,
            state: state.as_ref(),
        };
        let refresh = match sluice_events::refresh(&config, &ctx).await {
            Ok(r) => r,
            Err(e) => return (self.event_failed(channel, &e).await, None),
        };
        // A channel made without a title takes the page's or product's.
        let title = config.default_title(refresh.title.as_deref());
        let stored = async {
            let (inserted, updated) = self.store_event_items(channel, &refresh.items).await?;
            self.store
                .set_event_state(channel.id, Some(&refresh.state.to_string()))
                .await?;
            self.store
                .record_fetch_ok(
                    channel.id,
                    None,
                    None,
                    None,
                    Some(&title),
                    &time::format(refresh.next_check),
                )
                .await?;
            Ok::<_, StoreError>(RefreshOutcome::Updated { inserted, updated })
        }
        .await;
        match stored {
            Ok(outcome) => {
                tracing::debug!(
                    channel_id = channel.id,
                    event = config.event_type(),
                    "event channel checked"
                );
                (outcome, Some(None))
            }
            Err(e) => (self.database_failed(channel, &e).await, None),
        }
    }

    /// Records a failed check. Messages name hosts only (see
    /// `sluice-events`). A site that refused an automated check is asked
    /// again no sooner than in three hours.
    async fn event_failed(&self, channel: &Channel, err: &EventError) -> RefreshOutcome {
        let message = err.to_string();
        let mut next = self.next_check(channel, channel.error_count + 1);
        let floor = match err {
            EventError::Blocked(_) => Some(chrono::Duration::hours(3)),
            EventError::RateLimited(_) => Some(chrono::Duration::minutes(30)),
            _ => None,
        };
        if let Some(f) = floor {
            next = next.max(time::format(time::now() + f));
        }
        tracing::warn!(channel_id = channel.id, event = %channel.channel_type, error = %message, "event check failed");
        if let Err(e) = self
            .store
            .record_fetch_error(channel.id, &message, &next)
            .await
        {
            tracing::error!(channel_id = channel.id, error = %e, "could not record event error");
        }
        RefreshOutcome::Failed(message)
    }
}
