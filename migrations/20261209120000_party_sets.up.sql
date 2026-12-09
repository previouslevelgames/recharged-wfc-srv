-- The online partners of a set between parties of two (docs/profiles.md,
-- "Sets of a party"): home and away stay the two leaders, who answer,
-- report and forfeit; each partner plays from their own computer, with a
-- game of their own. NULL: a side of one player, or of one with a local
-- player 2 at the same computer.
ALTER TABLE matches
    ADD COLUMN home_partner BIGINT REFERENCES players ON DELETE SET NULL
        CHECK (home_partner NOT IN (home, away)),
    ADD COLUMN away_partner BIGINT REFERENCES players ON DELETE SET NULL
        CHECK (away_partner NOT IN (home, away, home_partner)),
    -- When each partner's game last said it is ready for the set, as
    -- home_game_ready_at and away_game_ready_at for the leaders' games.
    ADD COLUMN home_partner_game_ready_at TIMESTAMPTZ,
    ADD COLUMN away_partner_game_ready_at TIMESTAMPTZ;
-- A partner's sets, as matches_by_home and matches_by_away a leader's.
CREATE INDEX matches_by_home_partner ON matches (home_partner, created_at DESC)
    WHERE home_partner IS NOT NULL;
CREATE INDEX matches_by_away_partner ON matches (away_partner, created_at DESC)
    WHERE away_partner IS NOT NULL;
