ALTER TABLE online_match_sides RESET (fillfactor);
ALTER TABLE online_matches RESET (fillfactor);
DROP INDEX online_matches_in_progress;
CREATE INDEX online_matches_in_progress ON online_matches (last_report_at)
    WHERE state = 'in_progress';
DROP INDEX online_match_sides_left_at;
DROP INDEX online_match_sides_opened_at;
DROP INDEX online_matches_started_at;
DROP INDEX online_match_games_reported_at;
DROP INDEX player_identities_by_player;
DROP TABLE maintenance_runs;
