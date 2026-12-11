DROP INDEX matches_ready_checks;
ALTER TABLE matches
    DROP COLUMN ended_by,
    DROP COLUMN away_partner_ready_at,
    DROP COLUMN home_partner_ready_at,
    DROP COLUMN ready_check;
