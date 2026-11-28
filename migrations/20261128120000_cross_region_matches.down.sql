ALTER TABLE online_match_sides
    DROP CONSTRAINT online_match_sides_live,
    DROP COLUMN live_game,
    DROP COLUMN live_home,
    DROP COLUMN live_away,
    DROP COLUMN live_at;
ALTER TABLE online_match_events
    DROP CONSTRAINT online_match_events_match_id_side_fkey,
    ADD CONSTRAINT online_match_events_match_id_side_fkey FOREIGN KEY (match_id, side)
        REFERENCES online_match_sides ON DELETE CASCADE;
ALTER TABLE online_match_games
    DROP CONSTRAINT online_match_games_match_id_side_fkey,
    ADD CONSTRAINT online_match_games_match_id_side_fkey FOREIGN KEY (match_id, side)
        REFERENCES online_match_sides ON DELETE CASCADE;
ALTER TABLE online_match_sides DROP COLUMN release;
