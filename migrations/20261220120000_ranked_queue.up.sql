-- The RANKED queue (docs/profiles.md, "RANKED queue"): players who want a
-- RANKED match while they do something else, and the offers that put two of
-- them together. A row for every stay in the queue: the live ones have not
-- ended.
CREATE TABLE ranked_queue (
    entry_id   BIGSERIAL   PRIMARY KEY,
    player_id  BIGINT      NOT NULL REFERENCES players ON DELETE CASCADE,
    -- Where they joined: the game, the launcher, or a notice that someone waits.
    via        TEXT        NOT NULL CHECK (via IN ('game', 'launcher', 'notice')),
    -- The game's first four characters (R4QE).
    game       TEXT        NOT NULL,
    joined_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- The offer the entry has now, if any.
    offer_id   BIGINT,
    -- What the player is asked about, whether they stay, until they say:
    -- nobody waited any more, the opponent of an offer was gone, the player
    -- turned the connection down, or the two games found or kept none.
    notice     TEXT        CHECK (notice IN ('already_gone', 'opponent_gone', 'turned_down', 'no_connection')),
    -- An opponent not to be offered again soon, after an offer that failed.
    avoid_id    BIGINT     REFERENCES players ON DELETE SET NULL,
    avoid_until TIMESTAMPTZ,
    ended_at   TIMESTAMPTZ,
    outcome    TEXT        CHECK (outcome IN ('played', 'left', 'declined', 'unanswered', 'gone',
                                              'not_arrived')),
    -- What the player left for, as their game said (cup, challenge, local, ...).
    left_for   TEXT,
    CHECK ((ended_at IS NULL) = (outcome IS NULL))
);

-- A player is in the queue once.
CREATE UNIQUE INDEX ranked_queue_live ON ranked_queue (player_id) WHERE ended_at IS NULL;
CREATE INDEX ranked_queue_joined_at ON ranked_queue (joined_at);

-- Two players of the queue put together: both accept, then their games meet
-- in RANKED.
CREATE TABLE ranked_offers (
    offer_id     BIGSERIAL   PRIMARY KEY,
    -- The entry that waited longer, then the other.
    first_entry  BIGINT      NOT NULL REFERENCES ranked_queue ON DELETE CASCADE,
    second_entry BIGINT      NOT NULL REFERENCES ranked_queue ON DELETE CASCADE,
    offered_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    first_accepted_at  TIMESTAMPTZ,
    second_accepted_at TIMESTAMPTZ,
    -- Both accepted: their games are on their way to RANKED.
    going_at     TIMESTAMPTZ,
    ended_at     TIMESTAMPTZ,
    -- After their games met: refused (the connection turned down) or lost.
    outcome      TEXT        CHECK (outcome IN ('played', 'declined', 'unanswered', 'left', 'gone',
                                                'not_met', 'refused', 'lost')),
    CHECK ((ended_at IS NULL) = (outcome IS NULL))
);

ALTER TABLE ranked_queue
    ADD FOREIGN KEY (offer_id) REFERENCES ranked_offers ON DELETE SET NULL;
