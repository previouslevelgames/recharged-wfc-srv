-- Ready checks (docs/profiles.md, "Ready checks"): a set started with one
-- stays `challenged` until every computer of it answered READY, and goes at
-- once then. The one who started it is ready by starting it (home_ready_at);
-- away_ready_at is the challenged leader's READY (in a co-op set the
-- partner's), and the partners' READY are below. Unanswered for 60 seconds
-- it expires.
ALTER TABLE matches
    ADD COLUMN ready_check BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN home_partner_ready_at TIMESTAMPTZ,
    ADD COLUMN away_partner_ready_at TIMESTAMPTZ,
    -- Who ended the set before it went: declined it (NOT NOW in a ready
    -- check) or called it off. NULL when nobody did, or before 1.3.33.
    ADD COLUMN ended_by BIGINT REFERENCES players ON DELETE SET NULL;
-- The ready checks still waiting, which every sweep looks at.
CREATE INDEX matches_ready_checks ON matches (match_id)
    WHERE ready_check AND state = 'challenged';
