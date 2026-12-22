-- Keys that also identify a typed channel in "already subscribed?" checks
-- (JSON array of strings, see sluice_channels::lookup_keys): those of the
-- config the user asked for when it resolved to another one, e.g. a
-- YouTube @handle that became a channel id. NULL when there are none.
ALTER TABLE channels ADD COLUMN lookup_keys TEXT;
