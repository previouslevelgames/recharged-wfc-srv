-- The players each player blocked (docs/profiles.md, "Blocked players"): no
-- friend requests, party invites or challenges from them.
CREATE TABLE blocks (
    player_id  BIGINT      NOT NULL REFERENCES players ON DELETE CASCADE,
    blocked_id BIGINT      NOT NULL REFERENCES players ON DELETE CASCADE CHECK (blocked_id <> player_id),
    blocked_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (player_id, blocked_id)
);

-- Who blocked a player.
CREATE INDEX blocks_blocked_id ON blocks (blocked_id);
