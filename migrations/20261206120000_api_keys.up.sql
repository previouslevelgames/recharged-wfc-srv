-- Keys of the public API (docs/public-api.md): an owner makes one on the
-- API keys page of /admin for someone outside the server, with the actions
-- it may take. The key is shown once; the server keeps its SHA-256 only.
CREATE TABLE api_keys (
    api_key_id BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Who it is for, and anything worth knowing about it.
    name       TEXT        NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    note       TEXT        NOT NULL DEFAULT '' CHECK (length(note) <= 500),
    -- The key's first characters, to tell keys apart, and its SHA-256.
    prefix     TEXT        NOT NULL,
    sha256     BYTEA       NOT NULL UNIQUE,
    -- What it may do: `replays`, list and download ranked games' replays.
    actions    TEXT[]      NOT NULL
                           CHECK (cardinality(actions) >= 1 AND actions <@ ARRAY['replays']),
    created_by TEXT        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- None: until it is revoked.
    expires_at TIMESTAMPTZ,
    revoked_by TEXT,
    revoked_at TIMESTAMPTZ,
    CHECK ((revoked_by IS NULL) = (revoked_at IS NULL))
);

-- The addresses a key came from: one row per key and address, with the
-- address's country then and how often it asked.
CREATE TABLE api_key_addresses (
    api_key_id BIGINT      NOT NULL REFERENCES api_keys ON DELETE CASCADE,
    address    TEXT        NOT NULL,
    country    TEXT,
    first_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Every request with the key, and the replay files it got.
    requests   BIGINT      NOT NULL DEFAULT 1,
    downloads  BIGINT      NOT NULL DEFAULT 0,
    PRIMARY KEY (api_key_id, address)
);

-- The API lists kept replays by the time they came.
CREATE INDEX replays_received_at ON replays (received_at) WHERE file IS NOT NULL;
