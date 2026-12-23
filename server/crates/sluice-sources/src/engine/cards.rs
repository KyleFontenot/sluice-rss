//! Dashboard card channels (weather, markets, sky, calendar, scores):
//! refreshing one stores its cards in place (see `sluice-cards` and
//! migration 0018). Cards skip the feed pipeline (dedup, rules, full text):
//! they are Sluice's own summaries, not posts.

use sluice_cards::{CardConfig, CardError, Context, Keys};
use sluice_core::time;
use sluice_store::{Channel, NewCard, NewEntry, StoreError};

use super::{Engine, IconHint, RefreshOutcome};

impl Engine {
    /// The user's keys for card sources (Settings > Integrations).
    pub async fn card_keys(&self, user_id: i64) -> Result<Keys, StoreError> {
        let get = |key: &'static str| self.store.integration(user_id, key);
        Ok(Keys {
            finnhub: get(sluice_cards::FINNHUB_KEY).await?,
            alphavantage: get(sluice_cards::ALPHAVANTAGE_KEY).await?,
            thesportsdb: get(sluice_cards::THESPORTSDB_KEY).await?,
        })
    }

    /// Refreshes a card channel and stores what it made.
    pub(super) async fn check_card(&self, channel: &Channel) -> (RefreshOutcome, IconHint) {
        let config = channel
            .config
            .as_deref()
            .and_then(|c| serde_json::from_str(c).ok())
            .ok_or_else(|| CardError::invalid("card channel without a config"))
            .and_then(|json| CardConfig::from_parts(&channel.channel_type, json));
        let config = match config {
            Ok(c) => c,
            Err(e) => return (self.card_failed(channel, &e).await, None),
        };
        let loaded = async {
            let keys = self.card_keys(channel.user_id).await?;
            let secret = self.store.channel_secret(channel.id).await?;
            let previous = self
                .store
                .latest_card(channel.id, config.card_type())
                .await?;
            Ok::<_, StoreError>((keys, secret, previous))
        }
        .await;
        let (keys, secret, previous) = match loaded {
            Ok(l) => l,
            Err(e) => return (self.database_failed(channel, &e).await, None),
        };
        let previous_data = previous
            .as_ref()
            .and_then(|p| serde_json::from_str::<serde_json::Value>(&p.data).ok());
        let ctx = Context {
            http: sluice_cards::client(),
            now: time::now(),
            keys: &keys,
            secret: secret.as_deref(),
            previous: previous
                .as_ref()
                .zip(previous_data.as_ref())
                .map(|(p, d)| (p.period.as_str(), d)),
        };
        let refresh = match sluice_cards::refresh(&config, &ctx).await {
            Ok(r) => r,
            Err(e) => return (self.card_failed(channel, &e).await, None),
        };
        let stored = async {
            let (mut inserted, mut updated) = (0, 0);
            for item in &refresh.items {
                let entry = NewEntry {
                    guid: item.guid.clone(),
                    url: if item.url.is_empty() {
                        channel.feed_url.clone()
                    } else {
                        item.url.clone()
                    },
                    title: item.title.clone(),
                    content: item.html.clone(),
                    published_at: Some(time::format(item.published.min(ctx.now))),
                    ..NewEntry::default()
                };
                let data = item.data.to_string();
                let expires = time::format(item.expires_at);
                let (_, new) = self
                    .store
                    .store_card(
                        channel.user_id,
                        channel.id,
                        &NewCard {
                            entry: &entry,
                            card_type: &item.card_type,
                            period: &item.period,
                            data: &data,
                            expires_at: &expires,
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
            for card_type in &refresh.complete_types {
                let keep: Vec<&str> = refresh
                    .items
                    .iter()
                    .filter(|i| &i.card_type == card_type)
                    .map(|i| i.guid.as_str())
                    .collect();
                self.store
                    .expire_cards(channel.id, card_type, &keep)
                    .await?;
            }
            self.store
                .record_fetch_ok(
                    channel.id,
                    None,
                    None,
                    None,
                    None,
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
                    card = config.card_type(),
                    "card refreshed"
                );
                (outcome, Some(None))
            }
            Err(e) => (self.database_failed(channel, &e).await, None),
        }
    }

    /// Records a failed card refresh. The message never holds an address
    /// (a calendar's is a secret): `sluice-cards` names hosts only.
    async fn card_failed(&self, channel: &Channel, err: &CardError) -> RefreshOutcome {
        let message = err.to_string();
        let mut next = self.next_check(channel, channel.error_count + 1);
        if matches!(err, CardError::RateLimited(_)) {
            let floor = time::format(time::now() + chrono::Duration::minutes(30));
            next = next.max(floor);
        }
        tracing::warn!(channel_id = channel.id, card = %channel.channel_type, error = %message, "card refresh failed");
        if let Err(e) = self
            .store
            .record_fetch_error(channel.id, &message, &next)
            .await
        {
            tracing::error!(channel_id = channel.id, error = %e, "could not record card error");
        }
        RefreshOutcome::Failed(message)
    }
}
