-- The Streams page of /admin (docs/reports.md, "Streams"). How fast the
-- spectators who catch up and the replays the server sends may take its
-- upload, all of them together, in KiB a second: NULL, as fast as the
-- network takes them. The live part of the games is never held back.
ALTER TABLE stream_seats
    ADD COLUMN catch_up_kib INTEGER CHECK (catch_up_kib BETWEEN 1 AND 1048576);

-- What the spectators took each minute, by server (as `online_samples`),
-- for the Streams page and the Monitoring timeline. Kept 30 days.
CREATE TABLE stream_samples (
    at             TIMESTAMPTZ NOT NULL,
    server         TEXT        NOT NULL,
    -- The most at once: spectators of the launcher's Live page, admins
    -- watching, replays being downloaded.
    spectators     INTEGER     NOT NULL CHECK (spectators >= 0),
    admins         INTEGER     NOT NULL CHECK (admins >= 0),
    downloads      INTEGER     NOT NULL CHECK (downloads >= 0),
    -- Streams begun, refused (seats taken, paused), and ended by an owner
    -- (the stop or a lower limit).
    joins          INTEGER     NOT NULL CHECK (joins >= 0),
    refused        INTEGER     NOT NULL CHECK (refused >= 0),
    ended          INTEGER     NOT NULL CHECK (ended >= 0),
    -- Kept replays sent: downloads, and the games of a recorded set.
    replays        INTEGER     NOT NULL CHECK (replays >= 0),
    -- Bytes sent: the live part of the games, the part a spectator who
    -- came late caught up with, and the replays.
    live_bytes     BIGINT      NOT NULL CHECK (live_bytes >= 0),
    catch_up_bytes BIGINT      NOT NULL CHECK (catch_up_bytes >= 0),
    replay_bytes   BIGINT      NOT NULL CHECK (replay_bytes >= 0),
    -- The most games streaming to the server at once.
    games          INTEGER     NOT NULL CHECK (games >= 0),
    PRIMARY KEY (at, server)
);
