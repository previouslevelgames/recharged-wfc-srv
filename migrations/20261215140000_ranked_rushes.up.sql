-- Ranked Rushes (docs/events.md, "Ranked Rush"): a span of time in which the
-- RANKED results that count (`ranked_results`) of the matches that began in
-- it make a standings table of their own. Whoever leads it at the end wins.
-- Two Rushes never overlap.
CREATE TABLE ranked_rushes (
    rush_id      BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name         TEXT        NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    -- The matches that began from `starts_at`, before `ends_at`, count.
    starts_at    TIMESTAMPTZ NOT NULL,
    ends_at      TIMESTAMPTZ NOT NULL CHECK (ends_at > starts_at),
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- An admin called it off: nobody wins it.
    cancelled_at TIMESTAMPTZ,
    -- Its standings were made final (`ranked_rush_places`), once the matches
    -- that began before its end were over.
    settled_at   TIMESTAMPTZ,
    CHECK (cancelled_at IS NULL OR settled_at IS NULL)
);
CREATE INDEX ranked_rushes_by_end ON ranked_rushes (ends_at DESC);

-- A settled Rush's standings as they were made final, first place first.
-- They stay when a player is deleted, by the name they had.
CREATE TABLE ranked_rush_places (
    rush_id       BIGINT           NOT NULL REFERENCES ranked_rushes ON DELETE CASCADE,
    place         INTEGER          NOT NULL CHECK (place >= 1),
    player_id     BIGINT           REFERENCES players ON DELETE SET NULL,
    name          TEXT             NOT NULL,
    wins          INTEGER          NOT NULL CHECK (wins >= 0),
    losses        INTEGER          NOT NULL CHECK (losses >= 0),
    -- The average ELO the opponents had as each match began.
    opponents_elo DOUBLE PRECISION,
    last_win_at   TIMESTAMPTZ,
    PRIMARY KEY (rush_id, place)
);

-- A Rush's standings read the RANKED matches by their start.
CREATE INDEX online_matches_ranked_by_start ON online_matches (started_at) WHERE mode = 'ranked';
