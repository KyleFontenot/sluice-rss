//! Newsletters received by email: storing one message for a user.
//!
//! Whatever carries the mail (the inbound HTTP endpoint today) hands the
//! raw RFC 822 bytes to [`Engine::ingest_email`].

use std::sync::Arc;

use sluice_store::{Ingest, NEWSLETTER_TYPE, NewEntry, NewNotice, StoreError};

use super::Engine;
use crate::newsletter::{self, Email};

/// What became of an email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmailOutcome {
    /// A new entry in a newsletter channel.
    Stored {
        channel_id: i64,
        entry_id: i64,
        /// The sender's channel was created for this email.
        new_channel: bool,
    },
    /// The channel already has this message (same Message-ID).
    Duplicate {
        channel_id: i64,
        entry_id: Option<i64>,
    },
    /// A confirmation, welcome or sign-in mail, put in the notice list.
    /// `None` when the list already had it.
    Notice { notice_id: Option<i64> },
    /// The sender's channel is disabled: the mail was dropped.
    Ignored { channel_id: i64 },
}

#[derive(Debug, thiserror::Error)]
pub enum EmailError {
    #[error("not an email message")]
    NotAnEmail,
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl Engine {
    /// Stores an email for `user_id`: in the sender's newsletter channel
    /// (created on its first email, in the "Newsletters" Feed if the user
    /// has one, else their first Feed), or in the notice list when it is a
    /// confirmation, welcome or sign-in mail.
    pub async fn ingest_email(
        self: &Arc<Self>,
        user_id: i64,
        raw: &[u8],
    ) -> Result<EmailOutcome, EmailError> {
        let email = newsletter::parse_email(raw).ok_or(EmailError::NotAnEmail)?;

        if let Some(kind) = email.notice {
            let notice_id = self
                .store
                .add_notice(
                    user_id,
                    &NewNotice {
                        message_id: &email.message_id,
                        kind: kind.as_str(),
                        from_name: email.from_name.as_deref(),
                        from_address: email.from_address.as_deref(),
                        subject: &email.subject,
                        content: &email.content,
                    },
                )
                .await?;
            tracing::info!(user_id, kind = kind.as_str(), "newsletter notice received");
            return Ok(EmailOutcome::Notice { notice_id });
        }

        let (channel, new_channel) = self.newsletter_channel(user_id, &email).await?;
        if channel.disabled {
            return Ok(EmailOutcome::Ignored {
                channel_id: channel.id,
            });
        }
        if let Some(id) = self
            .store
            .entry_id_by_guid(channel.id, &email.message_id)
            .await?
        {
            return Ok(EmailOutcome::Duplicate {
                channel_id: channel.id,
                entry_id: Some(id),
            });
        }

        let entry = NewEntry {
            guid: email.message_id.clone(),
            url: email.entry_url(),
            title: email.subject.clone(),
            author: email.from_name.clone(),
            content: email.content.clone(),
            published_at: email.date.clone(),
            comments_url: None,
            enclosures: Vec::new(),
            engagement: None,
            comment_count: None,
            author_avatar: None,
            author_handle: None,
            social: false,
            ingest: Ingest::default(),
        };
        self.ingest(&channel, vec![entry], false, true).await?;
        let entry_id = self
            .store
            .entry_id_by_guid(channel.id, &email.message_id)
            .await?;
        let Some(entry_id) = entry_id else {
            // Stored by a concurrent delivery of the same message.
            return Ok(EmailOutcome::Duplicate {
                channel_id: channel.id,
                entry_id: None,
            });
        };
        tracing::info!(
            user_id,
            channel_id = channel.id,
            entry_id,
            "newsletter received"
        );
        Ok(EmailOutcome::Stored {
            channel_id: channel.id,
            entry_id,
            new_channel,
        })
    }

    /// The sender's channel, created when this is its first email.
    async fn newsletter_channel(
        self: &Arc<Self>,
        user_id: i64,
        email: &Email,
    ) -> Result<(sluice_store::Channel, bool), StoreError> {
        let url = email.channel_url();
        if let Some(channel) = self.store.newsletter_channel(user_id, &url).await? {
            return Ok((channel, false));
        }
        let config = serde_json::json!({
            "sender": email.sender_key(),
            "list_id": email.list_id,
            "from": email.from_address,
        });
        let site = email.site_url();
        let created = self
            .store
            .create_typed_channel(
                user_id,
                &url,
                Some(&email.channel_title()),
                site.as_deref(),
                NEWSLETTER_TYPE,
                Some(&config.to_string()),
            )
            .await;
        let channel = match created {
            Ok(channel) => channel,
            // Two first emails at once: the other one created it.
            Err(StoreError::Conflict(_)) => {
                return match self.store.newsletter_channel(user_id, &url).await? {
                    Some(channel) => Ok((channel, false)),
                    None => Err(StoreError::Conflict(
                        "an rss channel has this newsletter's address".into(),
                    )),
                };
            }
            Err(e) => return Err(e),
        };
        if let Some(feed_id) = self.store.newsletter_feed(user_id).await? {
            self.store.add_to_feed(user_id, feed_id, channel.id).await?;
        }
        tracing::info!(user_id, channel_id = channel.id, sender = %email.sender_key(), "newsletter channel created");
        if site.is_some() {
            self.spawn_icon_lookup(channel.id, Some(None));
        }
        let channel = self.store.channel(user_id, channel.id).await?;
        Ok((channel, true))
    }
}
