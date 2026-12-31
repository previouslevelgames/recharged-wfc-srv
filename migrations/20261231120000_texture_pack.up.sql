-- The HD texture pack the launcher offers to download (docs/profiles.md,
-- "Texture pack"), as owners set it on the admin dashboard's Settings page.
-- Every change is a new row with a new id; only the newest one is offered,
-- until it is removed, and the older ones stay as history. The server never
-- keeps the pack itself.
CREATE TABLE texture_packs (
    id         BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name       TEXT        NOT NULL,
    -- Who made it, whom the launcher names beside it.
    author     TEXT        NOT NULL,
    -- As the owner gave it: a Google Drive sharing link or the file's address.
    link       TEXT        NOT NULL,
    -- What the launcher saves it as.
    file_name  TEXT        NOT NULL,
    -- What the launcher checks the download against.
    bytes      BIGINT      NOT NULL CHECK (bytes > 0),
    sha256     TEXT        NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    -- The owners' Google addresses.
    posted_by  TEXT        NOT NULL,
    posted_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    removed_at TIMESTAMPTZ,
    removed_by TEXT
);
