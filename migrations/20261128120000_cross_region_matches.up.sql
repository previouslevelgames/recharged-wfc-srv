-- Matches of two releases (docs/reports.md, "Pairing"): Recharged 1.2 plays
-- across releases, so a side keeps its own game's release; the match's own
-- `release` is the first side's. Before, the sides of such a match opened a
-- match each: the server joins them once it starts (reports::join_split).
ALTER TABLE online_match_sides
    ADD COLUMN release TEXT CHECK (release IN ('R4QE', 'R4QP', 'R4QJ', 'R4QK'));
UPDATE online_match_sides s SET release = m.release
FROM online_matches m WHERE m.match_id = s.match_id;
ALTER TABLE online_match_sides ALTER COLUMN release SET NOT NULL;

-- A side moved to another match takes its games and its reports along.
ALTER TABLE online_match_games
    DROP CONSTRAINT online_match_games_match_id_side_fkey,
    ADD CONSTRAINT online_match_games_match_id_side_fkey FOREIGN KEY (match_id, side)
        REFERENCES online_match_sides ON DELETE CASCADE ON UPDATE CASCADE;
ALTER TABLE online_match_events
    DROP CONSTRAINT online_match_events_match_id_side_fkey,
    ADD CONSTRAINT online_match_events_match_id_side_fkey FOREIGN KEY (match_id, side)
        REFERENCES online_match_sides ON DELETE CASCADE ON UPDATE CASCADE;

-- The game being played and its goals, as the side's game last told them
-- (a `score` report, from Recharged 1.2); NULL once that game's own report
-- came, and for games that never tell.
ALTER TABLE online_match_sides
    ADD COLUMN live_game INTEGER CHECK (live_game BETWEEN 1 AND 9),
    ADD COLUMN live_home INTEGER CHECK (live_home BETWEEN 0 AND 99),
    ADD COLUMN live_away INTEGER CHECK (live_away BETWEEN 0 AND 99),
    ADD COLUMN live_at   TIMESTAMPTZ,
    ADD CONSTRAINT online_match_sides_live CHECK (
        (live_game IS NULL) = (live_home IS NULL)
        AND (live_game IS NULL) = (live_away IS NULL)
        AND (live_game IS NULL) = (live_at IS NULL));
