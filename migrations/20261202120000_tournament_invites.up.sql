-- Discord accounts an admin entered in a tournament open for entries
-- (docs/tournaments.md, "Entering players"), whose owners haven't signed in
-- to Recharged yet: each takes their place among the entrants the first
-- time a player with that Discord account is seen, while entries are open.
CREATE TABLE tournament_invites (
    tournament_id BIGINT      NOT NULL REFERENCES tournaments ON DELETE CASCADE,
    -- Discord's user id.
    discord_id    TEXT        NOT NULL CHECK (discord_id ~ '^[0-9]{1,20}$'),
    -- What the admin knew them by: a Discord username or a name on
    -- mariostrikers.gg; or the id.
    name          TEXT        NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    -- Their place in the order of entries once they come.
    invited_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tournament_id, discord_id)
);
