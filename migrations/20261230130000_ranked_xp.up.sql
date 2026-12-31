-- What a RANKED match gave each player in XP, as mariostrikers.gg answered
-- its report (docs/profiles.md, "XP"): the site works it out, the server
-- keeps it for the player it belongs to, who alone may see it.
ALTER TABLE mariostrikers_reports
    -- Each side's, JSON; NULL while it is still to come, and for a player
    -- the site shows no XP.
    ADD COLUMN home_xp    TEXT CHECK (home_xp IS NULL OR home_xp::jsonb IS NOT NULL),
    ADD COLUMN away_xp    TEXT CHECK (away_xp IS NULL OR away_xp::jsonb IS NOT NULL),
    -- When the site is asked for the match's XP again, NULL once nothing
    -- more is to come, and how often it was.
    ADD COLUMN xp_next_at TIMESTAMPTZ,
    ADD COLUMN xp_tries   INTEGER NOT NULL DEFAULT 0;
CREATE INDEX mariostrikers_reports_xp_waiting ON mariostrikers_reports (xp_next_at)
    WHERE xp_next_at IS NOT NULL;
