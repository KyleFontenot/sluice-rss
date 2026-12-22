-- Newsletters by email.
--
-- Mail reaches Sluice as a raw RFC 822 message POSTed to
-- /api/v1/inbound/email (by a Cloudflare Email Worker, or any other
-- transport), authenticated with a per-user inbound secret. Each sender
-- becomes a channel of channel_type 'newsletter' (kind 'feed', never
-- polled); its entries are the emails. Nothing here touches existing
-- tables, so this migration doesn't depend on any other after 0011.

-- One inbound secret per user. Only its SHA-256 is stored, like API tokens.
CREATE TABLE newsletter_inbound (
    user_id          INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    secret_hash      TEXT    NOT NULL UNIQUE,
    created_at       TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    -- The last mail accepted, and the address it was sent to (informative:
    -- mail is mapped to the user by the secret, not by the address).
    last_received_at TEXT,
    last_recipient   TEXT
);

-- Mails that aren't posts: "confirm your subscription", welcome mails,
-- sign-in codes. Shown in Settings, where the user can open them (e.g. to
-- click the confirmation link). Only the most recent are kept.
CREATE TABLE newsletter_notices (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    message_id   TEXT    NOT NULL,
    -- confirmation, welcome or login
    kind         TEXT    NOT NULL,
    from_name    TEXT,
    from_address TEXT,
    subject      TEXT    NOT NULL,
    -- Sanitised HTML.
    content      TEXT    NOT NULL,
    received_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (user_id, message_id)
);
CREATE INDEX newsletter_notices_user ON newsletter_notices (user_id, id);
