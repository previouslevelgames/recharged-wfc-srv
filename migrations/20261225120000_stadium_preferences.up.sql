-- The stadiums a player would like to meet more often in RANKED, and the
-- ones less often (docs/profiles.md, "Stadium preferences"): at most three
-- of each, by the rules' names, none in both.
ALTER TABLE players
    ADD COLUMN stadiums_liked    TEXT[] NOT NULL DEFAULT '{}' CHECK (cardinality(stadiums_liked) <= 3),
    ADD COLUMN stadiums_disliked TEXT[] NOT NULL DEFAULT '{}' CHECK (cardinality(stadiums_disliked) <= 3),
    ADD CHECK (NOT stadiums_liked && stadiums_disliked);
