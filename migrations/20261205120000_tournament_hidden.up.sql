-- A tournament an admin hid (docs/tournaments.md, "Hiding a tournament"):
-- when; null while the game lists it. Only one that is over is hidden.
ALTER TABLE tournaments ADD COLUMN hidden_at TIMESTAMPTZ;
