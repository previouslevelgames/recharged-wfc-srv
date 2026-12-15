-- The ELO each side's player had on mariostrikers.gg as their game began a
-- RANKED match (docs/reports.md, "ELO at the start"): the site rates the
-- match only after it, so this is the ELO the match was played at. `elo_at`
-- says when it was looked at; `elo` stays NULL for a player without one
-- (no Discord, no profile there, statistics hidden, no key).
ALTER TABLE online_match_sides
    ADD COLUMN elo    INTEGER,
    ADD COLUMN elo_at TIMESTAMPTZ;
