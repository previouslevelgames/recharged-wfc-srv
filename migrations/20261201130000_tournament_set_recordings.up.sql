-- A set's recording (docs/tournaments.md, "Watching a set"): once a set is
-- over, the games it counted, in order, so that its Watch plays them again
-- from their kept replays like one match of its best of. `recorded_at` is
-- when the server wrote them; NULL while the set is played (or opened again).
ALTER TABLE tournament_sets ADD COLUMN recorded_at TIMESTAMPTZ;

CREATE TABLE tournament_set_games (
    tournament_set_id BIGINT  NOT NULL REFERENCES tournament_sets ON DELETE CASCADE,
    -- Its number in the set: 1, 2, ...
    number            INTEGER NOT NULL CHECK (number >= 1),
    -- The online match and its game; no game for a match given up before it
    -- was played (it counts for the other player without a replay).
    match_id          BIGINT  REFERENCES online_matches ON UPDATE CASCADE ON DELETE SET NULL,
    game              INTEGER CHECK (game >= 1),
    -- The set's home player played the match's away side.
    flipped           BOOLEAN NOT NULL,
    -- The goals in the set's places, and the place that won it.
    home_goals        INTEGER NOT NULL,
    away_goals        INTEGER NOT NULL,
    winner            TEXT    NOT NULL CHECK (winner IN ('home', 'away')),
    -- Won because the other player gave the match up.
    forfeit           BOOLEAN NOT NULL,
    PRIMARY KEY (tournament_set_id, number)
);
