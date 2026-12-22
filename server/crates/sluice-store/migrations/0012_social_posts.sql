-- Social posts (Mastodon, Bluesky, Nitter-style feeds): who wrote them,
-- shown instead of a title, which they don't have.
--   author_avatar: the author's avatar URL (the original author's for a
--                  boost or repost).
--   author_handle: `@user@instance`, `@handle.bsky.social`, `@user`.
--   social:        1 when the entry is a social post (from a mastodon or
--                  bluesky channel, or a plain feed recognised as one
--                  account's posts); its title is then empty.
ALTER TABLE entries ADD COLUMN author_avatar TEXT;
ALTER TABLE entries ADD COLUMN author_handle TEXT;
ALTER TABLE entries ADD COLUMN social INTEGER NOT NULL DEFAULT 0;

-- Sync clients see these change too (an avatar filled in or moved).
DROP TRIGGER entries_log_update;
CREATE TRIGGER entries_log_update
AFTER UPDATE OF url, title, author, content, published_at, status, starred, comments_url, enclosures,
                filtered_reason, saved_at, ai_verdict, summary, author_avatar, author_handle, social
ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;

-- Posts stored before this had the start of their text (or their address)
-- as a title.
UPDATE entries SET social = 1, title = ''
 WHERE channel_id IN (SELECT id FROM channels WHERE channel_type IN ('mastodon', 'bluesky'));

-- Plain feeds of Mastodon accounts and Bluesky profiles. Their items had no
-- titles already; the next fetch fills in the authors.
UPDATE entries SET social = 1
 WHERE channel_id IN (
     SELECT id FROM channels
      WHERE channel_type = 'rss'
        AND (feed_url LIKE 'https://bsky.app/profile/%/rss'
             OR feed_url LIKE 'https://%/@%.rss'));

-- Channels gained `brand` and `is_social` (derived, not stored): send every
-- channel to sync clients again.
INSERT INTO changes (user_id, object_type, object_id, op)
SELECT user_id, 'channel', id, 'upsert' FROM channels ORDER BY id;
