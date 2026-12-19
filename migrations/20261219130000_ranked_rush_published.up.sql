-- A Ranked Rush's standings are the admins' alone until one publishes them
-- (docs/events.md, "Publishing the standings"), once they are final. None:
-- not published. Those final before this were public as they were.
ALTER TABLE ranked_rushes
    ADD COLUMN published_at TIMESTAMPTZ,
    ADD CHECK (published_at IS NULL OR settled_at IS NOT NULL);
UPDATE ranked_rushes SET published_at = settled_at;
