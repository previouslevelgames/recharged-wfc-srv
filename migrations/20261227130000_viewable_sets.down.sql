DROP FUNCTION viewable_online_match(BIGINT);
DROP INDEX matches_viewable;
ALTER TABLE matches DROP COLUMN viewable;
