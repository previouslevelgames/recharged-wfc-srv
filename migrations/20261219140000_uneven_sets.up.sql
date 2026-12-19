-- Two players against one (docs/profiles.md, "Two against one"): a set whose
-- sides have different numbers of players, as its challenge asked for and
-- its accept found the parties. The games play it only when told so: they
-- look for each other without the number of players in between.
ALTER TABLE matches
    ADD COLUMN uneven BOOLEAN NOT NULL DEFAULT false;
