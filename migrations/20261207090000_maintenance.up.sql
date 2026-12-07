-- The daily maintenance (src/maintenance.rs, docs/install.md "Daily
-- maintenance"): each run and what its tasks did, for the Database page.
CREATE TABLE maintenance_runs (
    run_id      BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    started_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ,
    -- [{task, count, bytes, ms, error}], in the order they ran.
    tasks       JSONB NOT NULL DEFAULT '[]',
    -- The database's size after the run.
    size_bytes  BIGINT
);
CREATE INDEX maintenance_runs_started_at ON maintenance_runs (started_at);

-- A player's WFC identities (player_identities_one_account leaves them out)
-- and the cascade when a player is deleted.
CREATE INDEX player_identities_by_player ON player_identities (player_id, provider);

-- The time ranges of the Monitoring and Stats pages.
CREATE INDEX online_match_games_reported_at ON online_match_games (reported_at);
CREATE INDEX online_matches_started_at ON online_matches (started_at);
CREATE INDEX online_match_sides_opened_at ON online_match_sides (opened_at);
CREATE INDEX online_match_sides_left_at ON online_match_sides (left_at)
    WHERE left_at IS NOT NULL;

-- Each report updates its match's and its side's row. Without an index on
-- last_report_at, and with room left on each page, PostgreSQL updates them
-- in place (HOT) instead of adding index entries each time. The matches in
-- progress are few: settling the idle ones reads them all.
DROP INDEX online_matches_in_progress;
CREATE INDEX online_matches_in_progress ON online_matches (match_id)
    WHERE state = 'in_progress';
ALTER TABLE online_matches SET (fillfactor = 80);
ALTER TABLE online_match_sides SET (fillfactor = 80);
