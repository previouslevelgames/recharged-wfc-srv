-- What outlives a server's restart (docs/install.md, "Updates and
-- restarts"): who is logged in, the relayed matches and the keys the server
-- signs with. Games go on while the server is gone, and come back to it.

-- Each time a server starts is a run. It says every few seconds that it is
-- there, and as it stops that it is gone.
CREATE TABLE server_runs (
    run_id       BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- The server by its host name, as in `online_samples`.
    server       TEXT        NOT NULL,
    version      TEXT        NOT NULL,
    started_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    heartbeat_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- NULL while it runs, and for good when it was killed: it is gone once
    -- its heartbeat is older than 30 seconds.
    stopped_at   TIMESTAMPTZ
);

-- Keys made by the first start that needs them and kept: NAS signs its login
-- tokens with one, the streams' watch tickets and the RANKED tickets have one
-- each.
CREATE TABLE server_keys (
    name       TEXT        PRIMARY KEY,
    key        BYTEA       NOT NULL CHECK (length(key) = 32),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- GPCM's logins, a profile's last one: what the server needs to know the
-- game again after it lost its connection (docs/login.md, "Coming back").
CREATE TABLE logins (
    profile_id   INTEGER     PRIMARY KEY REFERENCES profiles ON DELETE CASCADE,
    -- The run whose GPCM holds the login, or held it.
    run_id       BIGINT      NOT NULL REFERENCES server_runs ON DELETE CASCADE,
    -- SHA-256 of the login ticket (`lt`), which only the game has.
    ticket       BYTEA       NOT NULL CHECK (length(ticket) = 32),
    -- Where the GPCM connection and the NAS login came from.
    address      TEXT        NOT NULL,
    nas_address  TEXT        NOT NULL,
    logged_in_at TIMESTAMPTZ NOT NULL,
    -- The friend codes the game asked for.
    friends      INTEGER[]   NOT NULL DEFAULT '{}',
    -- The last `\status\`, as friends get it, DWC's status in it and since
    -- when.
    status       TEXT,
    locstring    TEXT        NOT NULL DEFAULT '',
    dwc_status   SMALLINT,
    status_since TIMESTAMPTZ,
    -- Whom its matchmaking was with: `anybody`, `friends`, or the set
    -- `match_id` that keeps the game (`set`).
    matchmaking  TEXT        CHECK (matchmaking IN ('anybody', 'friends', 'set')),
    match_id     BIGINT,
    room_players SMALLINT,
    -- An admin deleted its scores during the login.
    off_boards   BOOLEAN     NOT NULL DEFAULT false,
    -- When its connection ended without a logout; the game may come back for
    -- three minutes.
    ended_at     TIMESTAMPTZ
);
CREATE INDEX logins_by_run ON logins (run_id);

-- A relayed match goes on with the next run: its run, the address the games
-- know the relay by, its pair port (NULL: the shared port), and the games'
-- addresses as they moved.
ALTER TABLE relay_sessions
    ADD COLUMN run_id        BIGINT  REFERENCES server_runs ON DELETE SET NULL,
    ADD COLUMN relay_address TEXT,
    ADD COLUMN port          INTEGER;
CREATE INDEX relay_sessions_open ON relay_sessions (run_id) WHERE ended_at IS NULL;

-- A game's GPCM login that ended with the server's restart, as the game did
-- not come back.
ALTER TABLE online_match_sides
    DROP CONSTRAINT online_match_sides_left_how_check,
    ADD CONSTRAINT online_match_sides_left_how_check
        CHECK (left_how IN ('logout', 'closed', 'lost', 'replaced', 'banned', 'restart'));
