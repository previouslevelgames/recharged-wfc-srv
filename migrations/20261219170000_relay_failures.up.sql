-- The pairs of public IPs whose games failed to reach each other without the
-- NAT relay (docs/install.md, "NAT relay"), and when they last did, so a
-- restart of the server does not forget them. A row is of use for 24 hours,
-- and goes after that with the next failure.
CREATE TABLE relay_failures (
    -- The two in order, as text: a pair has one row.
    first_ip  TEXT        NOT NULL,
    second_ip TEXT        NOT NULL,
    failed_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (first_ip, second_ip)
);

-- A fourth reason to relay a pair: `failed_with_several` (in a set of three
-- or four computers, one of the two failed to reach several others lately).
ALTER TABLE relay_sessions
    DROP CONSTRAINT relay_sessions_reason_check,
    ADD CONSTRAINT relay_sessions_reason_check
        CHECK (reason IN ('always', 'new_port', 'failed_before', 'failed_with_several'));
