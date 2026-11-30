-- The RANKED matches reported to mariostrikers.gg (docs/reports.md,
-- "mariostrikers.gg"), one row per match: what was sent and how the site
-- answered. A row is made when the match is due, and sent until the site
-- takes it, refuses it, or the tries run out.
CREATE TABLE mariostrikers_reports (
    online_match_id BIGINT      PRIMARY KEY REFERENCES online_matches ON DELETE CASCADE,
    -- The match's id on the site: `wfc-<day it started>-<online_match_id>`.
    report_id       TEXT        NOT NULL UNIQUE,
    -- The report as sent, the site's POST /matches body.
    body            TEXT        NOT NULL CHECK (body::jsonb IS NOT NULL),
    -- `waiting` to be sent; `sent` (the site keeps it); `refused` (the site
    -- said no to it, `error` says why); `failed` (the tries ran out).
    state           TEXT        NOT NULL DEFAULT 'waiting'
                                CHECK (state IN ('waiting', 'sent', 'refused', 'failed')),
    -- Once sent: whether the site made it then (201) or had it (200), and
    -- its status there (`pending`, then `rated` or `rejected`).
    created         BOOLEAN,
    site_status     TEXT,
    tries           INTEGER     NOT NULL DEFAULT 0,
    error           TEXT,
    next_try_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    made_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    sent_at         TIMESTAMPTZ
);
CREATE INDEX mariostrikers_reports_waiting ON mariostrikers_reports (next_try_at)
    WHERE state = 'waiting';
