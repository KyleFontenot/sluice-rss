-- Digest mode per channel, and AI channels (briefing, catchup).
--
-- A channel in digest mode sends a summary of its posts every so often as
-- one entry of its own (entries.digest_meta set); the posts it covers point
-- at it (entries.in_digest). Briefing and catchup channels are channels
-- Sluice writes (kind 'digest', channel_type 'briefing' or 'catchup').
-- Only new columns and tables: nothing existing is rebuilt, so this
-- migration doesn't depend on any other after 0013.

-- For a digest, briefing or catch-up entry: what it covers and how it was
-- made (JSON: kind, covered_ids, generated_at, model, overview, sections...).
ALTER TABLE entries ADD COLUMN digest_meta TEXT;
-- For a post covered by a channel digest: that digest's entry.
ALTER TABLE entries ADD COLUMN in_digest INTEGER REFERENCES entries (id) ON DELETE SET NULL;
CREATE INDEX entries_in_digest ON entries (in_digest) WHERE in_digest IS NOT NULL;

-- Digest settings and schedule state, one row per channel that has (or
-- had) digest mode, and per briefing channel (whose schedule mirrors its
-- config).
CREATE TABLE channel_digests (
    channel_id    INTEGER PRIMARY KEY REFERENCES channels (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    enabled       INTEGER NOT NULL DEFAULT 1,
    -- JSON: {"type": "daily", "hour", "utc_offset_minutes"} |
    -- {"type": "every_hours", "hours"} | {"type": "every_posts", "count"}
    schedule      TEXT    NOT NULL,
    max_posts     INTEGER NOT NULL DEFAULT 40,
    -- Posts first seen from then on go into digests.
    covers_from   TEXT    NOT NULL,
    next_run_at   TEXT,
    last_run_at   TEXT,
    last_error    TEXT,
    last_entry_id INTEGER REFERENCES entries (id) ON DELETE SET NULL,
    created_at    TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at    TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX channel_digests_due ON channel_digests (next_run_at) WHERE enabled = 1;

-- Old digest jobs become digest mode or briefing channels (see
-- Store::migrate_legacy_digests); this records which channel each became.
ALTER TABLE digests ADD COLUMN migrated_channel_id INTEGER REFERENCES channels (id) ON DELETE SET NULL;

-- Whether models may think before answering (see THINKING_MODES): `auto`
-- asks OpenAI-compatible servers that support it (llama.cpp, vLLM, SGLang)
-- to skip thinking.
ALTER TABLE ai_settings ADD COLUMN thinking TEXT NOT NULL DEFAULT 'auto';
