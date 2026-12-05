-- How many spectators may watch the live games (docs/reports.md, "Seats"):
-- an owner sets it on the Maintenance page of /admin. One row; a NULL
-- limit is no limit, and no row at all is no limit at all.
CREATE TABLE stream_seats (
    only_row    BOOLEAN     PRIMARY KEY DEFAULT TRUE CHECK (only_row),
    -- Spectators of one match or tournament set.
    per_stream  INTEGER     CHECK (per_stream BETWEEN 0 AND 100000),
    -- Of all of them together.
    total       INTEGER     CHECK (total BETWEEN 0 AND 100000),
    -- Streams one address watches at once.
    per_address INTEGER     CHECK (per_address BETWEEN 1 AND 100000),
    changed_by  TEXT        NOT NULL,
    changed_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
