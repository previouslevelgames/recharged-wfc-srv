-- A tournament an admin archived (docs/tournaments.md, "Drafts, hiding and
-- the archive"): kept as a record, hidden from the game (`hidden_at` is set
-- too) and off the admin page's active tabs; null while it is not.
ALTER TABLE tournaments ADD COLUMN archived_at TIMESTAMPTZ;
