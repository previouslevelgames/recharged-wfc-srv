DROP FUNCTION coop_online_match(BIGINT);
ALTER TABLE matches
    DROP CONSTRAINT matches_coop_settled_check,
    DROP CONSTRAINT matches_coop_set_check,
    DROP COLUMN coop_result,
    DROP COLUMN coop;
