-- Lemmy channels, and Reddit set aside.
--
-- Entries gain comment_count: the number of comments the source reports
-- (Lemmy, Hacker News), refreshed with engagement on every poll that still
-- returns the post. NULL for sources without one.

ALTER TABLE entries ADD COLUMN comment_count INTEGER;

-- Reddit set aside.
--
-- Reddit closed its RSS feeds (November 2026) and its public API to
-- unregistered apps, so Sluice no longer polls Reddit channels. Existing
-- ones keep their entries (read state, stars, saved pages) until the user
-- unsubscribes; the scheduler skips channel_type 'reddit' (see
-- Store::due_channels), and the channel says why in last_error. Nothing is
-- deleted, so a future Reddit option (a paid API key) can pick them up again.

UPDATE channels
   SET last_error = 'Reddit closed its feeds in November 2026, so Sluice no longer checks this channel. Its posts stay until you unsubscribe',
       next_check_at = NULL
 WHERE channel_type = 'reddit';

-- Channels gained `unsupported` (derived, not stored): send the Reddit
-- channels to sync clients again.
INSERT INTO changes (user_id, object_type, object_id, op)
SELECT user_id, 'channel', id, 'upsert' FROM channels WHERE channel_type = 'reddit' ORDER BY id;
