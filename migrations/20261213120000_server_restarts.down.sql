UPDATE online_match_sides SET left_how = 'closed' WHERE left_how = 'restart';
ALTER TABLE online_match_sides
    DROP CONSTRAINT online_match_sides_left_how_check,
    ADD CONSTRAINT online_match_sides_left_how_check
        CHECK (left_how IN ('logout', 'closed', 'lost', 'replaced', 'banned'));
DROP INDEX relay_sessions_open;
ALTER TABLE relay_sessions
    DROP COLUMN run_id,
    DROP COLUMN relay_address,
    DROP COLUMN port;
DROP TABLE logins;
DROP TABLE server_keys;
DROP TABLE server_runs;
